use crate::cloudflare_auth::RelayRequestError;

pub(super) struct Client {
    stored: crate::cloudflare_auth::Credential,
}

impl Client {
    pub fn native(stored: crate::cloudflare_auth::Credential) -> Self {
        Self { stored }
    }

    pub async fn call(
        &mut self,
        name: &str,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, RelayRequestError> {
        self.call_with_origin(name, value).await.map(|(result, _)| result)
    }

    pub async fn call_with_origin(
        &mut self,
        name: &str,
        value: serde_json::Value,
    ) -> Result<(serde_json::Value, String), RelayRequestError> {
        let stored = self.stored.clone();
        let name = name.to_string();
        tokio::task::spawn_blocking(move || stored.relay_request_with_origin(&name, &value))
            .await
            .map_err(|_| super::bad("Cloudflare relay worker failed"))?
    }
}
