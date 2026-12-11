use super::*;
use crate::providers::pagination::{PageSync, cursor_page};
use reqwest::StatusCode;

impl Client {
    pub(super) async fn sync_titles(
        &self,
        storage: &dyn Storage,
        account: &str,
        access: &str,
        checkpoints: &dyn SyncCheckpoints,
    ) -> Result<SyncReport> {
        let resource = &manifest().resources[0];
        let mut run = PageSync::begin(storage, resource, checkpoints).await?;
        let mut offset = run.cursor::<u64>()?.unwrap_or(0);
        let mut restarted = false;
        loop {
            let request = self
                .http
                .get(format!("{}/api/gamelist/v2/users/me/titles", self.api_url))
                .bearer_auth(access)
                .query(&[
                    ("limit", PAGE_SIZE.to_string()),
                    ("offset", offset.to_string()),
                    ("categories", "ps5_native_game,ps4_game".into()),
                ]);
            let expired = if offset > 0 {
                &[StatusCode::BAD_REQUEST, StatusCode::RANGE_NOT_SATISFIABLE][..]
            } else {
                &[]
            };
            let Some(body): Option<Value> = cursor_page(request, expired).await? else {
                run.advance::<u64>(None).await?;
                if restarted {
                    return Err(ProviderError::Response);
                }
                restarted = true;
                offset = 0;
                continue;
            };
            let titles = body["titles"]
                .as_array()
                .or_else(|| body.as_array())
                .filter(|items| items.len() <= PAGE_SIZE)
                .ok_or(ProviderError::Response)?;
            let next = match body.get("nextOffset") {
                None | Some(Value::Null) => None,
                Some(value) => match value.as_u64().filter(|next| *next > offset) {
                    Some(next) => Some(next),
                    None => {
                        run.advance::<u64>(None).await?;
                        return Err(ProviderError::Response);
                    }
                },
            };
            let mut rows = Vec::with_capacity(titles.len());
            for item in titles {
                if let Some(row) = game(resource, account, item)? {
                    rows.push(row);
                }
            }
            run.store(titles.len(), rows).await?;
            run.advance(next.as_ref()).await?;
            match next {
                Some(next) => offset = next,
                None => return Ok(run.report),
            }
        }
    }
}
