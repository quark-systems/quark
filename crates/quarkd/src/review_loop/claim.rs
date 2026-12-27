//! One round at a time per task.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use quark_systems::PullRequest;

#[derive(Clone, Default)]
pub struct Claims(Arc<Mutex<HashSet<String>>>);

/// Held while a round runs; dropping it lets the task's next round start.
pub struct Claim {
    task: String,
    claims: Claims,
}

impl Claims {
    /// `None` while another round of `pr`'s task runs.
    pub fn claim(&self, pr: &PullRequest) -> Option<Claim> {
        // Only a task's pull requests get rounds; one without stands alone.
        self.take(pr.task_id.as_ref().unwrap_or(&pr.id))
    }

    fn take(&self, task: &str) -> Option<Claim> {
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        held.insert(task.to_owned()).then(|| Claim {
            task: task.to_owned(),
            claims: self.clone(),
        })
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut held = self.claims.0.lock().unwrap_or_else(PoisonError::into_inner);
        held.remove(&self.task);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_has_one_round_at_a_time() {
        let claims = Claims::default();
        let first = claims.take("tsk_1").unwrap();
        assert!(claims.take("tsk_1").is_none());
        assert!(claims.take("tsk_2").is_some());
        drop(first);
        assert!(claims.take("tsk_1").is_some());
    }
}
