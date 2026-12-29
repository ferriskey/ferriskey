use std::sync::Arc;

use crate::infrastructure::aegis::cache::AegisConfigCache;
use crate::infrastructure::client::cache::ClientCaches;
use crate::infrastructure::realm::cache::RealmCaches;
use crate::infrastructure::seawatch::repositories::security_event_postgres_repository::SecurityEventPiiCache;

#[derive(Debug, Clone)]
pub struct ConfigCaches {
    pub realm: RealmCaches,
    pub client: ClientCaches,
    pub aegis: Arc<AegisConfigCache>,
    pub security_event_pii: SecurityEventPiiCache,
}

impl ConfigCaches {
    pub fn clear(&self) {
        self.realm.clear();
        self.client.clear();
        self.aegis.clear();
        self.security_event_pii.clear();
    }
}
