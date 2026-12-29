//! Taking a Cluster away, confirmed by the Quark Cluster.
//!
//! A Cluster counts as deleted only once the Quark Cluster says it is
//! gone (204). Until then it is `deleting`: its keys and registration
//! code are cleared, nothing may wake, suspend or upgrade it, and Quark
//! Cloud asks again by itself with a growing wait: one minute after a
//! failed try, doubling up to one hour, and six minutes only when the
//! first ask left no answer (kept in the database so a restart loses
//! nothing). One Cluster's
//! failure never holds up the others.

use std::sync::Arc;
use std::time::Duration;

use time::OffsetDateTime;

use crate::clusters::DeleteError;
use crate::db::DataPlane;
use crate::App;

/// The person-visible answer when a Cluster is not gone yet. Says only
/// what was reached: it is being deleted, Quark goes on trying, and they
/// can try again.
pub const UNFINISHED_MESSAGE: &str =
    "This Cluster is still being deleted. Quark will keep trying, and you can try again.";

fn reason(e: &anyhow::Error) -> &'static str {
    match e.downcast_ref::<DeleteError>() {
        Some(DeleteError::Busy) => "busy",
        Some(DeleteError::Failed) => "delete_failed",
        Some(DeleteError::Unreachable) => "no answer",
        None => "no answer",
    }
}

/// How long to wait before asking again after `attempts` failed tries:
/// one minute, doubling, up to one hour. Zero attempts (just marked, the
/// first ask still running): six minutes, longer than the client's
/// 300-second ask, so the round does not ask again while the first one
/// is still running and count a busy answer as a failed try.
pub fn next_delay(attempts: i32) -> Duration {
    if attempts <= 0 {
        return Duration::from_secs(360);
    }
    let minutes = 1u64
        .checked_shl((attempts - 1).clamp(0, 6) as u32)
        .unwrap_or(60)
        .min(60);
    Duration::from_secs(minutes * 60)
}

/// Whether a `deleting` Cluster is due another ask at `now`.
pub fn due(dp: &DataPlane, now: OffsetDateTime) -> bool {
    match dp.last_delete_attempt_at {
        None => true,
        Some(last) => {
            now - last >= time::Duration::seconds(next_delay(dp.delete_attempts).as_secs() as i64)
        }
    }
}

/// What an ask of the Quark Cluster came to.
pub enum AskOutcome {
    /// The Quark Cluster confirmed the Cluster is gone.
    Gone,
    /// Asked, and it did not confirm. The Cluster stays `deleting`.
    Unfinished,
    /// Another ask holds the claim: nobody asked.
    NotClaimed,
}

/// Claims `id` and asks the Quark Cluster to take it away, marking it
/// `deleted` only on the confirmation. A failure is recorded (a longer
/// wait, and the instance administrator's way out becomes available).
/// The round passes `due_only`: it asks only when the wait has passed.
/// An error is a database error, not an unfinished deletion.
pub async fn ask_gateway(app: &App, id: &str, due_only: bool) -> Result<AskOutcome, anyhow::Error> {
    if !app.db.claim_delete(id, due_only).await? {
        return Ok(AskOutcome::NotClaimed);
    }
    let Some(clusters) = &app.clusters else {
        // A region `cluster` without a configured gateway counts as a
        // gateway that does not answer: never silently deleted.
        app.db.record_delete_attempt(id).await?;
        return Ok(AskOutcome::Unfinished);
    };
    match clusters.delete(id).await {
        Ok(()) => {
            if !app.db.finish_deleting(id).await? {
                tracing::warn!(data_plane = %id, "the Quark Cluster confirmed, but the Cluster was not deleting");
            }
            Ok(AskOutcome::Gone)
        }
        Err(e) => {
            let why = reason(&e);
            if e.downcast_ref::<DeleteError>() == Some(&DeleteError::Busy) {
                app.db.record_delete_busy(id).await?;
            } else {
                app.db.record_delete_attempt(id).await?;
            }
            tracing::warn!(data_plane = %id, reason = why, "the Quark Cluster didn't confirm the deletion");
            Ok(AskOutcome::Unfinished)
        }
    }
}

/// Takes a live Cluster away: marks it `deleting` first, then asks the
/// Quark Cluster. `Gone` once it is `deleted`, `Unfinished` (or
/// `NotClaimed`) while it stays `deleting`; an error is a database
/// error, which the caller answers as an internal error.
pub async fn delete_one(app: &App, dp: &DataPlane) -> Result<AskOutcome, anyhow::Error> {
    if dp.region != "cluster" {
        if app.db.begin_deleting(&dp.id).await? {
            if !app.db.finish_deleting(&dp.id).await? {
                tracing::warn!(data_plane = %dp.id, "a Cluster deployed by hand was not deleting");
            }
            return Ok(AskOutcome::Gone);
        }
        // Already deleting or deleted: a Cluster deployed by hand has no
        // gateway to wait on, so finish it now. A row that is gone
        // (the round finished the organisation) is gone too.
        let now = app.db.data_plane(&dp.id).await?;
        return match now.as_ref().map(|d| d.status.as_str()) {
            None => Ok(AskOutcome::Gone),
            Some("deleted") => Ok(AskOutcome::Gone),
            Some("deleting") => {
                let _ = app.db.finish_deleting(&dp.id).await?;
                Ok(AskOutcome::Gone)
            }
            _ => Err(anyhow::anyhow!("this Cluster is not deleting")),
        };
    }
    if !app.db.begin_deleting(&dp.id).await? {
        // Already deleting (a retry), deleted, or gone with the org.
        let now = app.db.data_plane(&dp.id).await?;
        match now.as_ref().map(|d| d.status.as_str()) {
            None => return Ok(AskOutcome::Gone),
            Some("deleted") => return Ok(AskOutcome::Gone),
            Some("deleting") => {}
            _ => return Err(anyhow::anyhow!("this Cluster is not deleting")),
        }
    }
    ask_gateway(app, &dp.id, false).await
}

/// Asks again for one `deleting` Cluster when its wait has passed.
/// Returns whether it asked.
pub async fn retry_if_due(app: &App, dp: &DataPlane, now: OffsetDateTime) -> anyhow::Result<bool> {
    if !due(dp, now) {
        return Ok(false);
    }
    if dp.region != "cluster" {
        let _ = app.db.finish_deleting(&dp.id).await?;
        return Ok(true);
    }
    match ask_gateway(app, &dp.id, true).await? {
        AskOutcome::NotClaimed => Ok(false),
        _ => Ok(true),
    }
}

/// One background round: recovers any Cluster an organisation being
/// deleted still holds live, asks again for every `deleting` Cluster
/// that is due (a few at a time), then finishes any organisation whose
/// last Cluster is gone. One Cluster's error never ends the round.
/// An ask that hangs holds up the next group of four and the finishing
/// of organisations, by up to the gateway's 300 seconds.
pub async fn sweep(app: &Arc<App>, now: OffsetDateTime) -> anyhow::Result<()> {
    if let Ok(started) = app.db.begin_deleting_in_deleting_orgs().await {
        // A Cluster deployed by hand has no gateway to ask: finish it
        // without asking, as delete_one does for another region.
        let mut ask: Vec<String> = Vec::new();
        for id in started {
            match app.db.data_plane(&id).await {
                Ok(Some(dp)) if dp.region != "cluster" => {
                    let _ = app.db.finish_deleting(&id).await;
                }
                Ok(Some(_)) => ask.push(id),
                _ => {}
            }
        }
        ask_many(app.clone(), ask).await;
    }
    let dps = match app.db.deleting_clusters().await {
        Ok(dps) => dps,
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "deletion round: listing deleting Clusters");
            vec![]
        }
    };
    for chunk in dps.chunks(4) {
        let mut set = tokio::task::JoinSet::new();
        for dp in chunk {
            set.spawn(retry_owned(app.clone(), dp.clone(), now));
        }
        while let Some(joined) = set.join_next().await {
            if let Err(e) = joined {
                tracing::warn!(error = %format!("{e:#}"), "deletion round: a Cluster's ask panicked");
            }
        }
    }
    finish_deleting_orgs(app).await
}

/// Asks the Quark Cluster for each of `ids`, four at a time: one that
/// hangs holds up the next group and the finishing of organisations,
/// by up to the gateway's 300 seconds.
async fn ask_many(app: Arc<App>, ids: Vec<String>) {
    for chunk in ids.chunks(4) {
        let mut set = tokio::task::JoinSet::new();
        for id in chunk {
            let app = app.clone();
            let id = id.clone();
            set.spawn(async move {
                if let Err(e) = ask_gateway(&app, &id, false).await {
                    tracing::warn!(data_plane = %id, error = %format!("{e:#}"), "deletion round: asking");
                }
            });
        }
        while set.join_next().await.is_some() {}
    }
}

async fn retry_owned(app: Arc<App>, dp: DataPlane, now: OffsetDateTime) -> anyhow::Result<()> {
    if let Err(e) = retry_if_due(&app, &dp, now).await {
        tracing::warn!(data_plane = %dp.id, error = %format!("{e:#}"), "deletion round: asking again");
    }
    Ok(())
}

/// Deletes every organisation whose deletion was asked for and whose
/// last Cluster is gone.
pub async fn finish_deleting_orgs(app: &App) -> anyhow::Result<()> {
    for org in app.db.deleting_orgs().await? {
        // delete_org checks under the org's row lock: a Cluster made
        // after the mark clears the mark and leaves the org; live
        // Clusters keep it waiting.
        match app.db.delete_org(&org).await {
            Ok(crate::db::OrgUpdate::Done) => {
                tracing::info!(org = %org, "the organisation is deleted: its last Cluster is gone")
            }
            Ok(crate::db::OrgUpdate::Superseded) => {
                tracing::warn!(org = %org, "the organisation is no longer being deleted: a Cluster was made after the mark")
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(org = %org, error = %format!("{e:#}"), "finishing the organisation's deletion")
            }
        }
    }
    Ok(())
}

/// Starts the round, like the update sweep: every minute, forever. The
/// wait between asks lives in the database, so a restart loses nothing.
pub fn spawn(app: Arc<App>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            if let Err(e) = sweep(&app, OffsetDateTime::now_utc()).await {
                tracing::warn!(error = %format!("{e:#}"), "deletion round");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_grows_from_one_minute_to_an_hour() {
        // Zero attempts: longer than the client's 300-second ask.
        assert_eq!(next_delay(0), Duration::from_secs(360));
        assert_eq!(next_delay(1), Duration::from_secs(60));
        assert_eq!(next_delay(2), Duration::from_secs(120));
        assert_eq!(next_delay(3), Duration::from_secs(240));
        assert_eq!(next_delay(4), Duration::from_secs(480));
        assert_eq!(next_delay(5), Duration::from_secs(960));
        assert_eq!(next_delay(6), Duration::from_secs(1920));
        assert_eq!(next_delay(7), Duration::from_secs(3600));
        assert_eq!(next_delay(30), Duration::from_secs(3600));
    }
}
