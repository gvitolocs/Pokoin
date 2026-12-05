//! pokoin-ops: failure mail, dead-man pings, the cross-host sentinel, and Postgres
//! backups / restore tests. See docs/BACKUPS_AND_ALERTS.md.

mod backup;
mod digest;
mod env;
mod hc;
mod health;
mod mail;
mod mailcheck;
mod nezopt;
mod notify;
mod pi;
mod pods;
mod secretary;
mod sentinel;
mod sys;
mod wal;
mod writer;

use anyhow::{anyhow, Result};
use clap::{Parser, Subcommand};
use std::io::Write;
use std::path::PathBuf;

#[derive(Parser)]
#[command(version, about = "Pokoin host operations")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Mail a failed unit's status and journal, and ping its dead-man check /fail.
    NotifyUnit {
        unit: String,
        /// The unit is a systemd --user unit.
        #[arg(long)]
        user: bool,
    },
    /// Print the commands that recreate the writer Postgres container from its record; runs no docker command.
    WriterRun {
        #[arg(long, value_name = "PATH")]
        expected: Option<PathBuf>,
        /// Named in the printed docker run only; the record holds no environment value.
        #[arg(long = "env-file", value_name = "PATH", default_value = writer::ENV_FILE_PLACEHOLDER)]
        env_file: String,
    },
    /// Compare the live writer Postgres container with its record: 1 on a difference, 2 when the record or docker inspect failed.
    WriterCheck {
        #[arg(long, value_name = "PATH")]
        expected: Option<PathBuf>,
    },
    /// Mail the weekly summary of deferred alerts.
    Digest {
        #[arg(long)]
        dry_run: bool,
    },
    /// Ping a dead-man check: ok (default), start or fail.
    HcPing {
        #[arg(long, conflicts_with = "unit")]
        slug: Option<String>,
        /// Derive the slug from a unit name and POKOIN_HC_SLUG_PREFIX.
        #[arg(long)]
        unit: Option<String>,
        kind: Option<String>,
    },
    /// Create or update every dead-man check (needs POKOIN_HC_API_KEY).
    HcProvision,
    /// Run the checks for this host and mail what changed.
    Sentinel {
        #[arg(long, value_enum)]
        role: sentinel::Role,
        /// Print findings and would-be events; no mail, no state change.
        #[arg(long)]
        dry_run: bool,
    },
    /// nezopt: probe the Pi, keep its up/down state, alert once per transition (see pi.rs).
    PiHealth {
        /// Declare planned work on the Pi for this long (e.g. 2h, 90m): alerts are held.
        #[arg(long, value_name = "DURATION", conflicts_with = "end_maintenance")]
        maintenance: Option<String>,
        /// What the maintenance is, for the notice.
        #[arg(long, default_value = "", requires = "maintenance")]
        reason: String,
        /// End a declared maintenance window now.
        #[arg(long)]
        end_maintenance: bool,
    },
    /// Exit non-zero unless the alert sender and recipient are configured (prints no values).
    MailConfigCheck {
        /// Test only: REPLACES the host's default env file list, so on a host it changes what is
        /// checked. Never pass it from an install script or unit. Repeatable.
        #[arg(long = "env-file", value_name = "PATH")]
        env_files: Vec<PathBuf>,
    },
    /// Print the commands that recreate the writer Postgres container from its record; runs no docker command.
    WriterRun {
        #[arg(long, value_name = "PATH")]
        expected: Option<PathBuf>,
        /// Named in the printed docker run only; the record holds no environment value.
        #[arg(long = "env-file", value_name = "PATH", default_value = "<ENV_FILE>")]
        env_file: String,
    },
    /// Compare the live writer Postgres container with its record: 1 on a difference, 2 when the record or docker inspect failed.
    WriterCheck {
        #[arg(long, value_name = "PATH")]
        expected: Option<PathBuf>,
    },
    #[command(subcommand)]
    Backup(BackupCmd),
    #[command(subcommand)]
    Wal(WalCmd),
}

#[derive(Subcommand)]
enum BackupCmd {
    /// Dump every database of the Pi standby to POKOIN_BACKUP_DIR, then upload.
    Dump,
    /// Copy finished local dump sets off-site with rclone.
    Upload,
    /// Keep the newest 14 sets and the newest 8 weekly sets.
    Prune {
        #[arg(long)]
        dry_run: bool,
    },
    /// Logical restore test of the newest (or the given) dump set.
    Verify {
        #[arg(long)]
        stamp: Option<String>,
    },
    /// Physical restore test from the wal-g mirror on mybook.
    PitrTest,
    /// Create the age key pair for dumps (identity 0600 + public recipient file).
    Keygen,
    /// Decrypt an .age file to stdout (still zstd-compressed) for a manual restore.
    Decrypt {
        file: PathBuf,
    },
}

#[derive(Subcommand)]
enum WalCmd {
    /// Upload and delete the standby's spooled WAL files.
    PushSpool {
        #[arg(long, default_value = "/srv/pokoin/postgres/wal-spool")]
        spool: PathBuf,
        #[arg(long, default_value = "/usr/local/bin/wal-g")]
        walg: String,
        /// wal-g env file of one store; repeat for several stores.
        #[arg(long = "env-file", required = true)]
        env_files: Vec<PathBuf>,
    },
}

fn main() {
    let cli = Cli::parse();
    // `mail-config-check --env-file` replaces the default file list (tests only); every other
    // invocation reads the host's default files.
    match &cli.cmd {
        Cmd::MailConfigCheck { env_files } if !env_files.is_empty() => env::load(env_files),
        _ => env::load(&env::default_files()),
    }
    if let Err(err) = run(cli) {
        eprintln!("pokoin-ops: {err:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::NotifyUnit { unit, user } => notify::run(&unit, user),
        Cmd::WriterRun { expected, env_file } => {
            writer::print_commands(&writer::record_path(expected.as_deref()), &env_file)
        }
        Cmd::WriterCheck { expected } => {
            match writer::compare(&writer::record_path(expected.as_deref())) {
                Err(err) => {
                    eprintln!("pokoin-ops: {err:#}");
                    std::process::exit(2);
                }
                Ok((_, diffs)) if diffs.is_empty() => {
                    println!("writer run matches the record");
                    Ok(())
                }
                Ok((_, diffs)) => {
                    for d in &diffs {
                        println!("{d}");
                    }
                    std::process::exit(1);
                }
            }
        }
        Cmd::HcPing { slug, unit, kind } => {
            let slug = match (slug, unit) {
                (Some(s), _) => s,
                (None, Some(u)) => hc::slug_for_unit(&hc::host_prefix(), &u),
                (None, None) => return Err(anyhow!("--slug or --unit is required")),
            };
            let kind = hc::Kind::parse(kind.as_deref().unwrap_or(""))?;
            if !hc::ping(&slug, kind, "")? {
                eprintln!("POKOIN_HC_PING_KEY not set; {slug} not pinged");
            }
            Ok(())
        }
        Cmd::MailConfigCheck { env_files } => mailcheck::run(&env_files),
        Cmd::Digest { dry_run } => digest::run(dry_run),
        Cmd::HcProvision => hc::provision(),
        Cmd::Sentinel { role, dry_run } => sentinel::run(role, dry_run),
        Cmd::PiHealth { maintenance, reason, end_maintenance } => {
            if maintenance.is_some() || end_maintenance {
                pi::maintenance(maintenance.as_deref(), &reason, end_maintenance)
            } else {
                pi::run()
            }
        }
        Cmd::Backup(cmd) => {
            let cfg = backup::Cfg::from_env;
            match cmd {
                BackupCmd::Dump => {
                    let cfg = cfg()?;
                    backup::dump(&cfg)?;
                    backup::upload(&cfg)
                }
                BackupCmd::Upload => backup::upload(&cfg()?),
                BackupCmd::Prune { dry_run } => backup::prune(&cfg()?, dry_run),
                BackupCmd::Verify { stamp } => backup::verify::run(&cfg()?, stamp),
                BackupCmd::PitrTest => backup::pitr::run(&cfg()?),
                BackupCmd::Keygen => {
                    let dir = env::home().join(".config/pokoin");
                    let id = env::get("POKOIN_BACKUP_AGE_IDENTITY").map(PathBuf::from).unwrap_or_else(|| dir.join("backup-age.key"));
                    let pubf = env::get("POKOIN_BACKUP_AGE_RECIPIENTS_FILE").map(PathBuf::from).unwrap_or_else(|| dir.join("backup-age.pub"));
                    backup::keygen(&id, &pubf)
                }
                BackupCmd::Decrypt { file } => {
                    let id = env::get("POKOIN_BACKUP_AGE_IDENTITY")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| env::home().join(".config/pokoin/backup-age.key"));
                    let identity = backup::read_identity(&id)?;
                    let mut r = backup::decrypt_reader(&file, &identity)?;
                    let stdout = std::io::stdout();
                    let mut lock = stdout.lock();
                    std::io::copy(&mut r, &mut lock)?;
                    lock.flush()?;
                    Ok(())
                }
            }
        }
        Cmd::Wal(WalCmd::PushSpool { spool, walg, env_files }) => wal::push_spool(&spool, &walg, &env_files).map(|_| ()),
    }
}
