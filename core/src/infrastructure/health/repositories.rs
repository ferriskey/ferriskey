use crate::domain::common::entities::app_errors::CoreError;
use crate::domain::health::entities::DatabaseHealthStatus;
use crate::domain::health::ports::HealthCheckRepository;
use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseConnection, Statement};
use tokio::time::Instant;

#[derive(Clone, Debug)]
pub struct PostgresHealthCheckRepository {
    db: DatabaseConnection,
}

impl PostgresHealthCheckRepository {
    pub fn new(db: DatabaseConnection) -> Self {
        Self { db }
    }

    async fn response_time_ms(&self) -> Result<u64, CoreError> {
        let start = Instant::now();

        let timeout_duration = tokio::time::Duration::from_secs(2);

        let result = tokio::time::timeout(
            timeout_duration,
            self.db.query_one_raw(Statement::from_string(
                DatabaseBackend::Postgres,
                "SELECT 1".to_owned(),
            )),
        )
        .await;

        match result {
            Ok(Ok(_)) => Ok(start.elapsed().as_millis() as u64),
            Ok(Err(e)) => Err(CoreError::ServiceUnavailable(e.to_string())),
            Err(_) => Err(CoreError::ServiceUnavailable(
                "Database query timeout after 2 seconds".to_string(),
            )),
        }
    }
}

impl HealthCheckRepository for PostgresHealthCheckRepository {
    async fn readness(&self) -> Result<DatabaseHealthStatus, CoreError> {
        match self.response_time_ms().await {
            Ok(response_time) => {
                let status = if response_time > 1000 {
                    "slow"
                } else {
                    "healthy"
                };

                Ok(DatabaseHealthStatus {
                    status: status.to_string(),
                    response_time_ms: Some(response_time),
                    error: None,
                })
            }
            Err(e) => Err(CoreError::ServiceUnavailable(e.to_string())),
        }
    }
}
