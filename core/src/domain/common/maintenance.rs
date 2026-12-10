use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[derive(Debug, Clone)]
pub struct MaintenanceLane(Arc<Semaphore>);

#[derive(Debug)]
pub struct MaintenanceTurn {
    _permit: Option<OwnedSemaphorePermit>,
}

impl MaintenanceLane {
    pub fn new() -> Self {
        Self(Arc::new(Semaphore::new(1)))
    }

    pub async fn turn(&self) -> MaintenanceTurn {
        MaintenanceTurn {
            _permit: self.0.clone().acquire_owned().await.ok(),
        }
    }
}

impl Default for MaintenanceLane {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[tokio::test]
    async fn sweeps_sharing_a_lane_run_one_at_a_time() {
        let lane = MaintenanceLane::new();
        let in_flight = Arc::new(AtomicUsize::new(0));
        let most_at_once = Arc::new(AtomicUsize::new(0));

        let sweeps: Vec<_> = (0..8)
            .map(|_| {
                let lane = lane.clone();
                let in_flight = in_flight.clone();
                let most_at_once = most_at_once.clone();

                tokio::spawn(async move {
                    let _turn = lane.turn().await;
                    let running = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    most_at_once.fetch_max(running, Ordering::SeqCst);
                    for _ in 0..4 {
                        tokio::task::yield_now().await;
                    }
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();

        for sweep in sweeps {
            sweep.await.unwrap();
        }

        assert_eq!(most_at_once.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_turn_given_back_lets_the_next_sweep_run() {
        let lane = MaintenanceLane::new();

        drop(lane.turn().await);
        let second = tokio::time::timeout(std::time::Duration::from_secs(1), lane.turn()).await;

        assert!(second.is_ok());
    }
}
