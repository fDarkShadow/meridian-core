// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use clap::ValueEnum;
use meridian_auth::AuthConfig;
use meridian_bus::{Bus, BusConfig};
use meridian_engine::{Db, Engine, EngineConfig, PayloadStore, SignalKeys};
use meridian_mail::{Mailer, MailerConfig, TemConfig, TemSender};
use meridian_observe::{FileSink, ObjectSink, OtlpSink, Sink, SyslogSink};
use meridian_secrets::{Keyring, PostgresSecrets};
use meridian_types::Secret;
use object_store::aws::AmazonS3Builder;
use object_store::local::LocalFileSystem;
use object_store::ObjectStore;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use sqlx::postgres::PgConnectOptions;

use crate::Result;

/// What a process does. A deployment gives each role as many replicas as it needs: any number of
/// them can run at the same time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Role {
    /// The control API.
    Api,
    /// Runs the nodes.
    Worker,
    /// Repairs what a crash left behind, and ends what lasts too long.
    Reconciler,
    /// Publishes the outbox to NATS.
    Relay,
    /// Announces the schedules that are due.
    Scheduler,
    /// Starts the executions of the webhooks and of the schedules.
    Triggers,
    /// Sends the audit log and the events to the sinks.
    Exporter,
    /// Sends the emails.
    Mailer,
    /// Looks for abnormal outgoing calls.
    Detector,
    /// Deletes old payloads and what the relay has published.
    Janitor,
}

/// A secret is never here: the file names the file that holds it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub listen: SocketAddr,
    pub database: DatabaseConfig,
    pub nats: NatsConfig,
    pub objects: ObjectsConfig,
    /// `SEC-003`: the key-encryption keys.
    pub keyring_file: PathBuf,
    /// `LIFE-023`: the keys that sign the signals of people.
    pub signal_keys_file: PathBuf,
    pub auth: AuthConfig,
    #[serde(default)]
    pub worker: WorkerSettings,
    #[serde(default)]
    pub retention: Retention,
    #[serde(default)]
    pub sinks: Vec<SinkConfig>,
    /// Without it, nobody is notified: the API still gives the links.
    #[serde(default)]
    pub email: Option<EmailConfig>,
}

/// `INFRA-012`: Scaleway Transactional Email.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmailConfig {
    #[serde(default = "default_email_endpoint")]
    endpoint: String,
    project_id: String,
    secret_key_file: PathBuf,
    from: String,
    /// The page `/answer` of the control API, as people reach it.
    answer_url: String,
    /// Who hears about abnormal egress.
    #[serde(default)]
    operators: Vec<String>,
}

fn default_email_endpoint() -> String {
    "https://api.scaleway.com/transactional-email/v1alpha1/regions/fr-par/emails".into()
}

impl EmailConfig {
    pub fn mailer(&self, engine: Engine) -> Result<Mailer> {
        let sender = TemSender::new(TemConfig {
            endpoint: self.endpoint.clone(),
            project_id: self.project_id.clone(),
            secret_key: read_secret(&self.secret_key_file)?,
            from: self.from.clone(),
        })?;
        let (answer_url, operators) = (self.answer_url.clone(), self.operators.clone());
        Ok(Mailer::new(engine, Arc::new(sender), MailerConfig { answer_url, operators }))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatabaseConfig {
    pub url_file: PathBuf,
    #[serde(default = "default_connections")]
    pub max_connections: u32,
}

fn default_connections() -> u32 {
    16
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NatsConfig {
    pub url: String,
    #[serde(default = "default_prefix")]
    pub prefix: String,
    #[serde(default = "default_replicas")]
    pub replicas: usize,
    #[serde(default)]
    pub login: Option<Login>,
    #[serde(default)]
    pub root_certificate: Option<PathBuf>,
}

fn default_prefix() -> String {
    "meridian".into()
}

fn default_replicas() -> usize {
    1
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Login {
    pub user: String,
    pub password_file: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ObjectsConfig {
    /// Every process has to see the same directory.
    Directory { path: PathBuf },
    S3 {
        endpoint: String,
        bucket: String,
        #[serde(default = "default_region")]
        region: String,
        access_key_id_file: PathBuf,
        secret_access_key_file: PathBuf,
        #[serde(default)]
        allow_http: bool,
    },
}

fn default_region() -> String {
    "us-east-1".into()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct WorkerSettings {
    pub concurrency: usize,
    pub max_memory_mib: usize,
    /// How long the work of a dead worker waits before another one takes it.
    pub lease_seconds: u64,
    /// Plain HTTP and private addresses, for local development only.
    pub allow_insecure_egress: bool,
}

impl Default for WorkerSettings {
    fn default() -> Self {
        Self {
            concurrency: 32,
            max_memory_mib: 512,
            lease_seconds: 30,
            allow_insecure_egress: false,
        }
    }
}

/// `OBS-009`
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Retention {
    pub payload_days: u64,
    pub outbox_hours: u64,
}

impl Default for Retention {
    fn default() -> Self {
        Self { payload_days: 30, outbox_hours: 24 }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SinkConfig {
    /// The position of the export is stored under this name.
    name: String,
    to: Destination,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Destination {
    File {
        path: PathBuf,
    },
    Objects {
        store: ObjectsConfig,
    },
    Syslog {
        address: String,
    },
    Otlp {
        endpoint: String,
        #[serde(default)]
        authorization_file: Option<PathBuf>,
    },
}

pub fn read<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let source = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(serde_json::from_slice(&source).map_err(|e| format!("{}: {e}", path.display()))?)
}

fn read_secret(path: &Path) -> Result<Secret<String>> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Secret::new(text.trim_end().to_string()))
}

#[allow(clippy::disallowed_methods)]
pub fn database_options(url_file: &Path) -> Result<PgConnectOptions> {
    let url = read_secret(url_file)?;
    // The error of the parser could quote the password.
    let options = url.expose_secret().parse::<PgConnectOptions>();
    let options = options.map_err(|_| format!("{}: not a Postgres URL", url_file.display()))?;
    Ok(options.application_name("meridian"))
}

impl ObjectsConfig {
    #[allow(clippy::disallowed_methods)]
    pub fn open(&self) -> Result<Arc<dyn ObjectStore>> {
        Ok(match self {
            Self::Directory { path } => {
                std::fs::create_dir_all(path)?;
                Arc::new(LocalFileSystem::new_with_prefix(path)?)
            }
            Self::S3 {
                endpoint,
                bucket,
                region,
                access_key_id_file,
                secret_access_key_file,
                allow_http,
            } => Arc::new(
                AmazonS3Builder::new()
                    .with_endpoint(endpoint)
                    .with_bucket_name(bucket)
                    .with_region(region)
                    .with_access_key_id(read_secret(access_key_id_file)?.expose_secret())
                    .with_secret_access_key(read_secret(secret_access_key_file)?.expose_secret())
                    .with_allow_http(*allow_http)
                    .build()?,
            ),
        })
    }
}

impl SinkConfig {
    pub fn open(&self) -> Result<Arc<dyn Sink>> {
        let name = &self.name;
        Ok(match &self.to {
            Destination::File { path } => Arc::new(FileSink::new(name, path)),
            Destination::Objects { store } => Arc::new(ObjectSink::new(name, store.open()?)),
            Destination::Syslog { address } => Arc::new(SyslogSink::new(name, address)),
            Destination::Otlp { endpoint, authorization_file } => {
                let authorization = authorization_file.as_deref().map(read_secret).transpose()?;
                Arc::new(OtlpSink::new(name, endpoint, authorization)?)
            }
        })
    }
}

impl Config {
    pub async fn db(&self) -> Result<Db> {
        let options = database_options(&self.database.url_file)?;
        Ok(Db::connect(options, self.database.max_connections).await?)
    }

    pub fn secrets(&self, db: Db) -> Result<PostgresSecrets> {
        Ok(PostgresSecrets::new(db, Keyring::read(&self.keyring_file)?))
    }

    pub fn engine(&self, db: Db) -> Result<Engine> {
        let keys = SignalKeys::new(Keyring::read(&self.signal_keys_file)?.into_keys())?;
        let mut config = EngineConfig::new(keys);
        config.lease = Duration::from_secs(self.worker.lease_seconds.max(1));
        Ok(Engine::new(db, PayloadStore::new(self.objects.open()?), config))
    }

    pub async fn bus(&self) -> Result<Bus> {
        if self.nats.url.contains('@') {
            return Err("the password of NATS goes into the file of `nats.login`".into());
        }
        let login = self.nats.login.as_ref();
        let login = login.map(|l| Ok((l.user.clone(), read_secret(&l.password_file)?)));
        let config = BusConfig {
            login: login.transpose().map_err(|e: crate::Error| e)?,
            root_certificate: self.nats.root_certificate.clone(),
            replicas: self.nats.replicas,
            ..BusConfig::new(&self.nats.url, &self.nats.prefix)
        };
        Ok(Bus::connect(&config).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_examples_are_valid() {
        let docker = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docker");
        let config: Config = read(&docker.join("config.example.json")).unwrap();
        assert!(!config.worker.allow_insecure_egress);
        read::<Config>(&docker.join("config.local.json")).unwrap();
    }

    #[test]
    fn a_bad_database_url_is_not_repeated() {
        let path = std::env::temp_dir().join(format!("url-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, "postgres://u:hunter2@[broken").unwrap();
        let error = database_options(&path).unwrap_err().to_string();
        std::fs::remove_file(&path).unwrap();
        assert!(!error.contains("hunter2"), "{error}");
    }
}
