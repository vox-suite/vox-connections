use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use super::*;
use crate::providers::pagination::{PageToken, cursor_page};

const PAGE_SIZE: usize = 25;

#[derive(Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
enum MailCursor {
    Full {
        history_id: String,
        page: PageToken,
    },
    Changes {
        history_id: String,
        page: Option<PageToken>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        details: Option<MessagePosition>,
    },
}

#[derive(Serialize, Deserialize)]
struct MessagePosition {
    fingerprint: String,
    processed: usize,
}

impl MessagePosition {
    fn fingerprint(ids: &[String]) -> String {
        let mut hash = Sha256::new();
        for id in ids {
            hash.update((id.len() as u64).to_be_bytes());
            hash.update(id.as_bytes());
        }
        URL_SAFE_NO_PAD.encode(hash.finalize())
    }
}

#[derive(Deserialize)]
struct MessageId {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Messages {
    #[serde(default)]
    messages: Vec<MessageId>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct MessageChange {
    message: MessageId,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct HistoryRecord {
    messages: Vec<MessageId>,
    messages_added: Vec<MessageChange>,
    messages_deleted: Vec<MessageChange>,
    labels_added: Vec<MessageChange>,
    labels_removed: Vec<MessageChange>,
}

impl HistoryRecord {
    fn changed_messages(self) -> impl Iterator<Item = MessageId> {
        let changes = self
            .messages_added
            .into_iter()
            .chain(self.messages_deleted)
            .chain(self.labels_added)
            .chain(self.labels_removed);
        self.messages
            .into_iter()
            .chain(changes.map(|change| change.message))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Changes {
    #[serde(default)]
    history: Vec<HistoryRecord>,
    next_page_token: Option<String>,
    history_id: String,
}

struct MailPage {
    ids: Vec<String>,
    next: MailCursor,
    finished: bool,
}

fn history_id(id: &str) -> Result<String> {
    id.parse::<u64>()
        .map(|_| id.to_owned())
        .map_err(|_| ProviderError::Response)
}

impl Client {
    pub(super) async fn sync_gmail(&self, access: &str, run: &mut PageSync<'_>) -> Result<()> {
        let mut cursor = run.cursor::<MailCursor>()?;
        let mut restarted = false;
        loop {
            let page = match cursor.as_ref() {
                Some(MailCursor::Changes {
                    history_id, page, ..
                }) => {
                    self.changed_messages(access, history_id, page.as_ref(), run)
                        .await?
                }
                Some(MailCursor::Full { history_id, page }) => {
                    self.list_messages(access, history_id, Some(page), run)
                        .await?
                }
                None => {
                    // Capture the head before listing, so arrivals and label edits during backfill are replayed.
                    let profile: Value = get_json(
                        self.http
                            .get(format!("{}/profile", self.gmail_url))
                            .bearer_auth(access),
                    )
                    .await?;
                    let id = history_id(
                        profile["historyId"]
                            .as_str()
                            .ok_or(ProviderError::Response)?,
                    )?;
                    self.list_messages(access, &id, None, run).await?
                }
            };
            let Some(page) = page else {
                run.advance::<MailCursor>(None).await?;
                if restarted {
                    return Err(ProviderError::Response);
                }
                restarted = true;
                cursor = None;
                continue;
            };
            self.store_messages(access, &page.ids, &mut cursor, run)
                .await?;
            run.advance(Some(&page.next)).await?;
            if page.finished {
                return Ok(());
            }
            cursor = Some(page.next);
        }
    }

    async fn store_messages(
        &self,
        access: &str,
        ids: &[String],
        cursor: &mut Option<MailCursor>,
        run: &mut PageSync<'_>,
    ) -> Result<()> {
        // maxResults bounds history records, not the number of messages in a bulk label change.
        let fingerprint = (ids.len() > PAGE_SIZE).then(|| MessagePosition::fingerprint(ids));
        let mut processed = match cursor.as_ref() {
            Some(MailCursor::Changes {
                details: Some(pos), ..
            }) if Some(&pos.fingerprint) == fingerprint.as_ref() && pos.processed <= ids.len() => {
                pos.processed
            }
            _ => 0,
        };
        for chunk in ids[processed..].chunks(PAGE_SIZE) {
            let mut rows = Vec::with_capacity(chunk.len());
            for id in chunk {
                if provider_id(id)
                    && let Some(row) = self.message(access, id).await?
                {
                    rows.push(row);
                }
            }
            run.store(chunk.len(), rows).await?;
            processed += chunk.len();
            if processed < ids.len()
                && let Some(MailCursor::Changes { details, .. }) = cursor
                && let Some(fingerprint) = &fingerprint
            {
                *details = Some(MessagePosition {
                    fingerprint: fingerprint.clone(),
                    processed,
                });
                run.advance(cursor.as_ref()).await?;
            }
        }
        Ok(())
    }

    async fn list_messages(
        &self,
        access: &str,
        history_id: &str,
        page: Option<&PageToken>,
        run: &mut PageSync<'_>,
    ) -> Result<Option<MailPage>> {
        let mut request = self
            .http
            .get(format!("{}/messages", self.gmail_url))
            .bearer_auth(access)
            .query(&[("maxResults", PAGE_SIZE)]);
        if let Some(page) = page {
            request = request.query(&[("pageToken", &page.value)]);
        }
        let expired = if page.is_some() {
            &[StatusCode::BAD_REQUEST][..]
        } else {
            &[]
        };
        let Some(messages): Option<Messages> = cursor_page(request, expired).await? else {
            return Ok(None);
        };
        if messages.messages.len() > PAGE_SIZE {
            return Err(ProviderError::Response);
        }
        let next = run.page_token(page, messages.next_page_token).await?;
        let finished = next.is_none();
        let next = match next {
            Some(page) => MailCursor::Full {
                history_id: history_id.into(),
                page,
            },
            None => MailCursor::Changes {
                history_id: history_id.into(),
                page: None,
                details: None,
            },
        };
        Ok(Some(MailPage {
            ids: messages.messages.into_iter().map(|m| m.id).collect(),
            next,
            finished,
        }))
    }

    async fn changed_messages(
        &self,
        access: &str,
        start: &str,
        page: Option<&PageToken>,
        run: &mut PageSync<'_>,
    ) -> Result<Option<MailPage>> {
        let mut request = self
            .http
            .get(format!("{}/history", self.gmail_url))
            .bearer_auth(access)
            .query(&[
                ("maxResults", PAGE_SIZE.to_string()),
                ("startHistoryId", start.into()),
            ]);
        if let Some(page) = page {
            request = request.query(&[("pageToken", &page.value)]);
        }
        // Gmail documents 404 for an expired startHistoryId. Expired page tokens can return 400.
        let expired = if page.is_some() {
            &[StatusCode::BAD_REQUEST, StatusCode::NOT_FOUND][..]
        } else {
            &[StatusCode::NOT_FOUND][..]
        };
        let Some(changes): Option<Changes> = cursor_page(request, expired).await? else {
            return Ok(None);
        };
        if changes.history.len() > PAGE_SIZE {
            return Err(ProviderError::Response);
        }
        let next = run.page_token(page, changes.next_page_token).await?;
        let finished = next.is_none();
        let history_id = if finished {
            history_id(&changes.history_id)?
        } else {
            start.to_owned()
        };
        let ids: BTreeSet<_> = changes
            .history
            .into_iter()
            .flat_map(HistoryRecord::changed_messages)
            .map(|m| m.id)
            .collect();
        Ok(Some(MailPage {
            ids: ids.into_iter().collect(),
            next: MailCursor::Changes {
                history_id,
                page: next,
                details: None,
            },
            finished,
        }))
    }

    async fn message(&self, access: &str, id: &str) -> Result<Option<(String, Data)>> {
        let request = self
            .http
            .get(format!("{}/messages/{id}", self.gmail_url))
            .bearer_auth(access)
            .query(&[
                ("format", "metadata"),
                ("metadataHeaders", "Subject"),
                ("metadataHeaders", "From"),
            ]);
        let Some(message): Option<Value> = cursor_page(request, &[StatusCode::NOT_FOUND]).await?
        else {
            return Ok(None);
        };
        // messages.list excludes Spam and Trash by default; apply the same scope to history.
        let excluded = message["labelIds"].as_array().is_some_and(|labels| {
            labels
                .iter()
                .any(|label| matches!(label.as_str(), Some("SPAM" | "TRASH")))
        });
        Ok(if excluded {
            None
        } else {
            gmail_row(id, &message)
        })
    }
}
