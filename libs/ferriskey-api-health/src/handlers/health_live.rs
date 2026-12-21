use chrono::Utc;
use ferriskey_api_core::api_entities::response::Response;
use serde::Serialize;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct HealthLiveResponse {
    pub status: String,
    pub timestamp: String,
    pub message: String,
}

pub async fn health_live() -> Response<HealthLiveResponse> {
    Response::OK(HealthLiveResponse {
        message: "Service is live".to_string(),
        timestamp: Utc::now().to_rfc3339(),
        status: "ok".to_string(),
    })
}
