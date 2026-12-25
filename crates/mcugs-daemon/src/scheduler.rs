use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use mcugs_core::config::parse_cron_schedule;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::supervisor::DaemonManager;

/// Spawn a background cron scheduler for automated per-server hot backups.
pub fn spawn_backup_scheduler(
    manager: Arc<DaemonManager>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut next_runs: HashMap<String, (String, DateTime<Utc>)> = HashMap::new();
        let mut ticker = tokio::time::interval(Duration::from_secs(30));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    check_and_run_due_backups(&manager, &mut next_runs).await;
                }
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }
    })
}

async fn check_and_run_due_backups(
    manager: &Arc<DaemonManager>,
    next_runs: &mut HashMap<String, (String, DateTime<Utc>)>,
) {
    let _ = manager.sync_registry().await;
    let servers = match manager.list_servers().await {
        Ok(s) => s,
        Err(_) => return,
    };

    let now = Utc::now();
    for info in servers {
        let Ok(sup) = manager.get_supervisor(&info.name).await else {
            continue;
        };
        let Ok(cfg) = sup.reload_config().await else {
            continue;
        };

        let cron_expr = cfg.backup.cron.trim();
        if !cfg.backup.enabled || cron_expr.is_empty() {
            next_runs.remove(&info.name);
            continue;
        }

        let Ok(schedule) = parse_cron_schedule(cron_expr) else {
            continue;
        };

        let needs_init = match next_runs.get(&info.name) {
            Some((prev_expr, _)) => prev_expr != cron_expr,
            None => true,
        };

        if needs_init {
            if let Some(next_dt) = schedule.upcoming(Utc).next() {
                next_runs.insert(info.name.clone(), (cron_expr.to_string(), next_dt));
            }
            continue;
        }

        let is_due = next_runs
            .get(&info.name)
            .is_some_and(|(_, due_at)| now >= *due_at);

        if is_due {
            if let Some(next_dt) = schedule.upcoming(Utc).next() {
                next_runs.insert(info.name.clone(), (cron_expr.to_string(), next_dt));
            }
            info!(server = %info.name, "触发定时自动备份");
            match sup.create_backup(Some("scheduled".to_string())).await {
                Ok(b) => {
                    info!(server = %info.name, archive = %b.filename, "定时备份完成");
                    let _ = sup.prune_backups(None).await;
                }
                Err(err) => {
                    warn!(server = %info.name, error = %err, "定时备份失败");
                }
            }
        }
    }
}
