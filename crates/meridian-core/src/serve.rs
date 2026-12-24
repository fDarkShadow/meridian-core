// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::sync::Arc;
use std::time::Duration;

use axum::routing::get;
use axum::Router;
use clap::ValueEnum;
use meridian_api::Api;
use meridian_auth::{Authenticator, Roles};
use meridian_bus::Relay;
use meridian_egress::{Detector, DetectorConfig, Egress, EgressConfig};
use meridian_engine::{Db, Engine, Reconciler};
use meridian_observe::Exporter;
use meridian_runtime::Runtime;
use meridian_secrets::Connections;
use meridian_triggers::{Scheduler, Triggers};
use meridian_worker::{Worker, WorkerConfig};
use tokio::net::TcpListener;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tracing::{info, warn};

use crate::config::{Config, Retention, Role};
use crate::Result;

const RELAY_EVERY: Duration = Duration::from_millis(200);
const SWEEP_EVERY: Duration = Duration::from_secs(5);
const REDISPATCH_AFTER: Duration = Duration::from_secs(60);
const SCHEDULE_EVERY: Duration = Duration::from_secs(1);
const EXPORT_EVERY: Duration = Duration::from_secs(5);
const MAIL_EVERY: Duration = Duration::from_secs(5);
const COUNT_EVERY: Duration = Duration::from_secs(15);
const DETECT_EVERY: Duration = Duration::from_secs(300);
const CLEAN_EVERY: Duration = Duration::from_secs(600);
/// A pod has 30 seconds to stop. The worker gives its nodes 25 of them.
const STOP_WITHIN: Duration = Duration::from_secs(28);
const LAST_REQUESTS: Duration = Duration::from_secs(10);

type Stop = watch::Receiver<bool>;

pub async fn serve(config: Config, roles: &[Role]) -> Result<()> {
    let roles = if roles.is_empty() { Role::value_variants() } else { roles };
    let db = config.db().await?;
    let engine = config.engine(db.clone())?;
    let bus = config.bus().await?;
    let secrets = config.secrets(db.clone())?;
    let connections = Connections::new(db.clone(), secrets.clone());
    let triggers = Triggers::new(engine.clone(), secrets.clone());
    let runtime = Runtime::new()?;
    let (stopper, stop) = watch::channel(false);
    let mut tasks: JoinSet<Result<()>> = JoinSet::new();

    let mut http = health(engine.clone());
    for role in roles {
        let stop = stop.clone();
        match role {
            Role::Api => {
                let roles = Roles::new(db.clone());
                http = meridian_api::router(Api {
                    engine: engine.clone(),
                    bus: bus.clone(),
                    authenticator: Authenticator::new(config.auth.clone(), roles.clone())?,
                    roles,
                    connections: connections.clone(),
                    triggers: triggers.clone(),
                    runtime: runtime.clone(),
                });
            }
            Role::Worker => {
                let allow_insecure = config.worker.allow_insecure_egress;
                if allow_insecure {
                    warn!("nodes can reach private addresses: never do this in production");
                }
                let egress = EgressConfig { allow_insecure, ..EgressConfig::default() };
                let egress = Egress::new(connections.clone(), Arc::new(secrets.clone()), egress)?;
                let settings = WorkerConfig {
                    concurrency: config.worker.concurrency,
                    max_memory_bytes: config.worker.max_memory_mib << 20,
                    ..WorkerConfig::new(uuid::Uuid::now_v7().to_string())
                };
                let (engine, bus, runtime) = (engine.clone(), bus.clone(), runtime.clone());
                let worker = Worker::new(engine, bus, egress.clone(), runtime, settings);
                let ended = stop.clone();
                tasks.spawn(async move { Ok(worker.run(ended).await?) });
                tasks.spawn(count(egress, db.clone(), stop));
            }
            Role::Reconciler => {
                tasks.spawn(reconcile(engine.clone(), stop));
            }
            Role::Relay => {
                let relay = Relay::new(db.clone(), bus.clone());
                tasks.spawn(async move {
                    relay.run(RELAY_EVERY, stop).await;
                    Ok(())
                });
            }
            Role::Scheduler => {
                let scheduler = Scheduler::new(db.clone(), bus.clone());
                tasks.spawn(async move {
                    scheduler.run(SCHEDULE_EVERY, stop).await;
                    Ok(())
                });
            }
            Role::Triggers => {
                let (triggers, bus) = (triggers.clone(), bus.clone());
                tasks.spawn(async move {
                    let events = async {
                        triggers.run(SCHEDULE_EVERY, stop.clone()).await;
                        Ok(())
                    };
                    tokio::try_join!(events, triggers.claim_windows(&bus, stop.clone()))?;
                    Ok(())
                });
            }
            Role::Exporter => {
                let sinks: Vec<_> =
                    config.sinks.iter().map(|sink| sink.open()).collect::<Result<_>>()?;
                if sinks.is_empty() {
                    info!("there is no sink, so nothing is exported");
                    continue;
                }
                let (exporter, bus) = (Exporter::new(engine.clone(), sinks), bus.clone());
                tasks.spawn(async move {
                    exporter.run(&bus, EXPORT_EVERY, stop).await;
                    Ok(())
                });
            }
            Role::Mailer => {
                let Some(email) = &config.email else {
                    info!("there is no `email` in the configuration, so no email is sent");
                    continue;
                };
                let mailer = email.mailer(engine.clone())?;
                tasks.spawn(async move {
                    mailer.run(MAIL_EVERY, stop).await;
                    Ok(())
                });
            }
            Role::Detector => {
                tasks.spawn(detect(Detector::new(db.clone(), DetectorConfig::default()), stop));
            }
            Role::Janitor => {
                let relay = Relay::new(db.clone(), bus.clone());
                tasks.spawn(clean(engine.clone(), relay, config.retention.clone(), stop));
            }
        }
    }
    let listener = TcpListener::bind(config.listen).await?;
    tasks.spawn(listen(listener, http, stop));
    info!(?roles, address = %config.listen, "meridian runs");
    supervise(tasks, stopper).await
}

pub async fn mcp(config: meridian_mcp::Config, address: &str) -> Result<()> {
    let (stopper, stop) = watch::channel(false);
    let mut tasks = JoinSet::new();
    let listener = TcpListener::bind(address).await?;
    info!(tenant = %config.tenant, address, "the MCP server runs");
    tasks.spawn(listen(listener, meridian_mcp::router(config)?, stop));
    supervise(tasks, stopper).await
}

/// Stops everything on a signal, or as soon as one task ends: the platform starts the process
/// again, and nothing runs with a part missing.
async fn supervise(mut tasks: JoinSet<Result<()>>, stopper: watch::Sender<bool>) -> Result<()> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut result = tokio::select! {
        _ = terminate.recv() => Ok(()),
        interrupted = tokio::signal::ctrl_c() => Ok(interrupted?),
        ended = tasks.join_next() => match ended {
            Some(Ok(Err(e))) => Err(e),
            Some(Err(e)) => Err(e.into()),
            Some(Ok(Ok(()))) | None => Err("a part ended before it was asked to".into()),
        },
    };
    info!("meridian stops");
    stopper.send_replace(true);
    let drain = async {
        while let Some(ended) = tasks.join_next().await {
            if let Err(e) = ended.map_err(crate::Error::from).and_then(|ended| ended) {
                warn!(error = %e, "a part did not stop well");
                if result.is_ok() {
                    result = Err(e);
                }
            }
        }
    };
    if tokio::time::timeout(STOP_WITHIN, drain).await.is_err() {
        warn!("some parts did not stop in time");
    }
    result
}

/// For the processes that do not serve the API.
fn health(engine: Engine) -> Router {
    let ready = move || {
        let engine = engine.clone();
        async move {
            match engine.ping().await {
                Ok(()) => Ok("ok"),
                Err(_) => Err(axum::http::StatusCode::SERVICE_UNAVAILABLE),
            }
        }
    };
    Router::new().route("/healthz", get(|| async { "ok" })).route("/readyz", get(ready))
}

async fn listen(listener: TcpListener, router: Router, mut stop: Stop) -> Result<()> {
    let mut stopped = stop.clone();
    let serve = axum::serve(listener, router).with_graceful_shutdown(async move {
        let _ = stopped.wait_for(|stop| *stop).await;
    });
    // A connection that stays open, such as a websocket, does not hold the process back.
    let patience = async {
        let _ = stop.wait_for(|stop| *stop).await;
        tokio::time::sleep(LAST_REQUESTS).await;
    };
    tokio::select! {
        ended = serve => Ok(ended?),
        () = patience => Ok(()),
    }
}

async fn reconcile(engine: Engine, mut stop: Stop) -> Result<()> {
    let reconciler = Reconciler::new(engine, REDISPATCH_AFTER);
    while !*stop.borrow() {
        match reconciler.sweep().await {
            Ok(report) if report != Default::default() => info!(?report, "swept"),
            Ok(_) => {}
            Err(e) => warn!(error = %e, "the sweep failed"),
        }
        pause(SWEEP_EVERY, &mut stop).await;
    }
    Ok(())
}

async fn count(egress: Egress, db: Db, mut stop: Stop) -> Result<()> {
    while !*stop.borrow() {
        pause(COUNT_EVERY, &mut stop).await;
        if let Err(e) = egress.write_usage(&db).await {
            warn!(error = %e, "the use of the network could not be written");
        }
    }
    Ok(())
}

async fn detect(detector: Detector, mut stop: Stop) -> Result<()> {
    while !*stop.borrow() {
        if let Err(e) = detector.sweep().await {
            warn!(error = %e, "the detector failed");
        }
        pause(DETECT_EVERY, &mut stop).await;
    }
    Ok(())
}

async fn clean(engine: Engine, relay: Relay, keep: Retention, mut stop: Stop) -> Result<()> {
    let payloads = Duration::from_secs(keep.payload_days * 86_400);
    let outbox = Duration::from_secs(keep.outbox_hours * 3600);
    while !*stop.borrow() {
        match engine.purge_old_payloads(payloads).await {
            Ok((0, 0)) => {}
            Ok((executions, events)) => {
                info!(executions, events, "purged");
                continue;
            }
            Err(e) => warn!(error = %e, "the purge failed"),
        }
        if let Err(e) = relay.trim(outbox).await {
            warn!(error = %e, "the outbox could not be trimmed");
        }
        pause(CLEAN_EVERY, &mut stop).await;
    }
    Ok(())
}

async fn pause(time: Duration, stop: &mut Stop) {
    tokio::select! {
        () = tokio::time::sleep(time) => {}
        _ = stop.changed() => {}
    }
}
