// SPDX-FileCopyrightText: 2026 Florian Schaal
// SPDX-License-Identifier: BUSL-1.1
// Change Date: one year after this version is published. Change License: Apache-2.0.

mod admin;
mod config;
mod relocate;
mod serve;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use meridian_observe::JsonLogs;
use meridian_types::TenantId;
use tracing::error;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::EnvFilter;

use crate::admin::Plan;
use crate::config::Role;
use crate::relocate::Place;

type Error = Box<dyn std::error::Error + Send + Sync>;
type Result<T, E = Error> = std::result::Result<T, E>;

/// Durable workflow orchestration engine.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Runs the engine, or some of its roles.
    Serve {
        #[arg(long)]
        config: PathBuf,
        /// Every role when it is left out.
        #[arg(long, value_enum, value_delimiter = ',')]
        roles: Vec<Role>,
    },
    /// Runs the MCP server of one tenant.
    Mcp {
        #[arg(long)]
        config: PathBuf,
        #[arg(long, default_value = "0.0.0.0:8080")]
        listen: String,
    },
    /// Creates a tenant whose administrators have `role` at the identity provider. Running it
    /// again only changes the limits and the permissions of the role.
    CreateTenant {
        /// The login that owns the schema: the engine itself cannot create a tenant.
        #[arg(long)]
        owner_database_url_file: PathBuf,
        #[arg(long)]
        id: Option<uuid::Uuid>,
        #[arg(long)]
        name: String,
        #[arg(long)]
        admin_role: String,
        #[arg(long, value_enum, default_value = "standard")]
        plan: Plan,
    },
    /// Ends the executions of a tenant and refuses every change, until `unfreeze-tenant`.
    FreezeTenant {
        /// The owner of the schema, the object store and the keyring of an engine.
        #[arg(long)]
        at: PathBuf,
        #[arg(long)]
        tenant: uuid::Uuid,
        #[arg(long)]
        motif: String,
    },
    UnfreezeTenant {
        #[arg(long)]
        at: PathBuf,
        #[arg(long)]
        tenant: uuid::Uuid,
    },
    /// Copies a frozen tenant to another engine, where it stays frozen until `unfreeze-tenant`.
    MoveTenant {
        #[arg(long)]
        from: PathBuf,
        #[arg(long)]
        to: PathBuf,
        #[arg(long)]
        tenant: uuid::Uuid,
    },
    /// Looks for references to objects that are missing, after a restore. Prints them, and fails
    /// when there is one.
    CheckObjects {
        #[arg(long)]
        config: PathBuf,
    },
    /// Wraps the keys of the tenants with the newest key of the keyring.
    RotateKeys {
        #[arg(long)]
        config: PathBuf,
    },
    /// Prints a keyring with a new key. Encrypt it with SOPS before you store it.
    NewKeyring {
        #[arg(long)]
        id: String,
    },
    /// Makes a component out of a node compiled for wasm32-unknown-unknown.
    PackNode { module: PathBuf, component: PathBuf },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let filter = EnvFilter::try_from_env("MERIDIAN_LOG").unwrap_or_else(|_| "info".into());
    // Standard output belongs to the commands that print a result.
    tracing_subscriber::registry().with(filter).with(JsonLogs::new(std::io::stderr())).init();
    match run(cli.command).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!(error = %e, "meridian stops");
            ExitCode::FAILURE
        }
    }
}

async fn run(command: Command) -> Result<()> {
    match command {
        Command::Serve { config, roles } => serve::serve(config::read(&config)?, &roles).await,
        Command::Mcp { config, listen } => serve::mcp(config::read(&config)?, &listen).await,
        Command::CreateTenant { owner_database_url_file, id, name, admin_role, plan } => {
            let id = id.unwrap_or_else(uuid::Uuid::now_v7);
            admin::create_tenant(&owner_database_url_file, id, &name, &admin_role, plan).await?;
            println!("{id}");
            Ok(())
        }
        Command::FreezeTenant { at, tenant, motif } => {
            Place::open(&at).await?.freeze(TenantId(tenant), &motif).await
        }
        Command::UnfreezeTenant { at, tenant } => {
            Place::open(&at).await?.unfreeze(TenantId(tenant)).await
        }
        Command::MoveTenant { from, to, tenant } => {
            let (from, to) = (Place::open(&from).await?, Place::open(&to).await?);
            println!("{}", from.move_tenant(&to, TenantId(tenant)).await?);
            Ok(())
        }
        Command::CheckObjects { config } => admin::check_objects(&config::read(&config)?).await,
        Command::RotateKeys { config } => {
            println!("{}", admin::rotate_keys(&config::read(&config)?).await?);
            Ok(())
        }
        Command::NewKeyring { id } => {
            println!("{}", admin::new_keyring(&id));
            Ok(())
        }
        Command::PackNode { module, component } => admin::pack_node(&module, &component),
    }
}
