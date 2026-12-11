use super::*;
use crate::providers::pagination::{PageToken, cursor_page};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct CalendarCursor {
    window_at: DateTime<Utc>,
    page: PageToken,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Events {
    items: Vec<Value>,
    time_zone: Option<String>,
    next_page_token: Option<String>,
}

impl Client {
    pub(super) async fn sync_calendar(&self, access: &str, run: &mut PageSync<'_>) -> Result<()> {
        let mut cursor = run.cursor::<CalendarCursor>()?;
        let mut restarted = false;
        loop {
            // Every page must use exactly the same timeMin and timeMax, including on a retry.
            let window_at = cursor
                .as_ref()
                .map(|c| c.window_at)
                .unwrap_or_else(Utc::now);
            let mut request = self
                .http
                .get(&self.calendar_url)
                .bearer_auth(access)
                .query(&[
                    ("singleEvents", "true"),
                    ("showDeleted", "true"),
                    ("maxResults", "250"),
                    ("timeMin", &(window_at - TimeDelta::days(30)).to_rfc3339()),
                    ("timeMax", &(window_at + TimeDelta::days(90)).to_rfc3339()),
                ]);
            if let Some(cursor) = &cursor {
                request = request.query(&[("pageToken", &cursor.page.value)]);
            }
            let expired = if cursor.is_some() {
                &[StatusCode::BAD_REQUEST, StatusCode::GONE][..]
            } else {
                &[]
            };
            let Some(page): Option<Events> = cursor_page(request, expired).await? else {
                run.advance::<CalendarCursor>(None).await?;
                if restarted {
                    return Err(ProviderError::Response);
                }
                restarted = true;
                cursor = None;
                continue;
            };
            if page.items.len() > 250 {
                return Err(ProviderError::Response);
            }
            let next = run
                .page_token(cursor.as_ref().map(|c| &c.page), page.next_page_token)
                .await?;
            let zone = page
                .time_zone
                .as_deref()
                .and_then(|zone| zone.parse::<Tz>().ok());
            let rows = page
                .items
                .iter()
                .filter_map(|item| calendar_row(item, zone))
                .collect();
            run.store(page.items.len(), rows).await?;
            cursor = next.map(|page| CalendarCursor { window_at, page });
            run.advance(cursor.as_ref()).await?;
            if cursor.is_none() {
                return Ok(());
            }
        }
    }
}
