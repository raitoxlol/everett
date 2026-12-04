use crate::cloudflare_auth::RelayRequestError;

pub(super) struct Client {
    stored: crate::cloudflare_auth::Credential,
    origin: String,
}

impl Client {
    pub fn native(stored: crate::cloudflare_auth::Credential, origin: String) -> Self {
        Self { stored, origin }
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub async fn call(
        &mut self,
        name: &str,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, RelayRequestError> {
        let stored = self.stored.clone();
        let origin = self.origin.clone();
        let name = name.to_string();
        tokio::task::spawn_blocking(move || stored.relay_request(&origin, &name, &value))
            .await
            .map_err(|_| super::bad("Cloudflare relay worker failed"))?
    }
}
