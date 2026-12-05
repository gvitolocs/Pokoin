//! The nezopt marketplace writer container, recorded as the `docker run` that created it.
//! `deploy/ops/nezopt-user/writer-postgres.expected.json` is the record, `writer-run` prints
//! the commands an operator runs by hand and `writer-check` (and the sentinel) compare the
//! live container with it. The inspect template names single fields and never `.Config.Env`,
//! so no environment value of the container is read into this process.

use crate::{env, sys};
use anyhow::{bail, Context, Result};
use serde::{de::DeserializeOwned, Deserialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The record's location on the host, relative to the home directory.
pub const DEFAULT_RECORD: &str = ".config/pokoin/writer-postgres.expected.json";

/// What `writer-run` prints for the env file an operator passes to the docker run.
pub const ENV_FILE_PLACEHOLDER: &str = "<ENV_FILE>";

/// The tab-separated fields `INSPECT_FORMAT` prints, in that order.
pub const FIELDS: [&str; 12] = [
    "image_id",
    "entrypoint",
    "cmd",
    "user",
    "stop_signal",
    "restart",
    "memory",
    "memory_swap",
    "shm_size",
    "ports",
    "mounts",
    "networks",
];

/// One `docker inspect --format` template, printing each field of `FIELDS` as JSON on one
/// line. `.Config` as a whole and `.Config.Env` are never named: the environment of the
/// writer holds its password, and none of it belongs here.
pub const INSPECT_FORMAT: &str = concat!(
    "{{json .Image}}\t",
    "{{json .Config.Entrypoint}}\t",
    "{{json .Config.Cmd}}\t",
    "{{json .Config.User}}\t",
    "{{json .Config.StopSignal}}\t",
    "{{json .HostConfig.RestartPolicy.Name}}\t",
    "{{json .HostConfig.Memory}}\t",
    "{{json .HostConfig.MemorySwap}}\t",
    "{{json .HostConfig.ShmSize}}\t",
    "{{json .HostConfig.PortBindings}}\t",
    "{{json .Mounts}}\t",
    "{{json .NetworkSettings.Networks}}",
);

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expected {
    pub name: String,
    pub image_id: String,
    pub image_ref: String,
    pub entrypoint: Vec<String>,
    pub cmd: Vec<String>,
    pub user: String,
    pub stop_signal: String,
    pub restart: String,
    pub memory: u64,
    pub memory_swap: u64,
    pub shm_size: u64,
    pub ports: Vec<ExpectedPort>,
    pub mounts: Vec<ExpectedMount>,
    pub networks: Vec<ExpectedNetwork>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedPort {
    pub container: String,
    pub host_ip: String,
    pub host_port: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedMount {
    pub r#type: String,
    pub source: String,
    pub destination: String,
    pub rw: bool,
}

/// `ip: None` means the address is assigned by Docker and is not compared.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedNetwork {
    pub name: String,
    pub ip: Option<String>,
}

/// What the live container is, from one `docker inspect` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Live {
    pub image_id: String,
    pub entrypoint: Vec<String>,
    pub cmd: Vec<String>,
    pub user: String,
    pub stop_signal: String,
    pub restart: String,
    pub memory: u64,
    pub memory_swap: u64,
    pub shm_size: u64,
    pub ports: Vec<LivePort>,
    pub mounts: Vec<LiveMount>,
    pub networks: Vec<LiveNetwork>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivePort {
    pub container: String,
    pub host_ip: String,
    pub host_port: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveMount {
    pub kind: String,
    pub source: String,
    pub destination: String,
    pub rw: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveNetwork {
    pub name: String,
    pub ip: String,
}

#[derive(Debug, Deserialize)]
struct Binding {
    #[serde(rename = "HostIp")]
    host_ip: String,
    #[serde(rename = "HostPort")]
    host_port: String,
}

#[derive(Debug, Deserialize)]
struct MountJson {
    #[serde(rename = "Type")]
    kind: String,
    #[serde(rename = "Source")]
    source: String,
    #[serde(rename = "Destination")]
    destination: String,
    #[serde(rename = "RW")]
    rw: bool,
}

#[derive(Debug, Deserialize)]
struct NetworkJson {
    #[serde(rename = "IPAddress")]
    ip_address: String,
}

pub fn default_record() -> PathBuf {
    env::home().join(DEFAULT_RECORD)
}

/// The record to use: `--expected` when given, the host's default otherwise.
pub fn record_path(cli: Option<&Path>) -> PathBuf {
    cli.map_or_else(default_record, PathBuf::from)
}

pub fn load_expected(path: &Path) -> Result<Expected> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("record {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("record {}", path.display()))
}

fn cell<T: DeserializeOwned>(raw: &str, name: &str) -> Result<T> {
    serde_json::from_str(raw.trim()).with_context(|| format!("inspect field `{name}`"))
}

/// A cell that Docker prints as JSON `null` when the container was created without that
/// setting: `null` is the empty value, so an absent list differs from the record instead of
/// failing the parse (`writer-check` would exit 2 and the sentinel would report the check
/// itself rather than the container).
fn cell_or_empty<T: DeserializeOwned + Default>(raw: &str, name: &str) -> Result<T> {
    cell::<Option<T>>(raw, name).map(Option::unwrap_or_default)
}

/// The one line `INSPECT_FORMAT` prints for a container.
pub fn parse_inspect(line: &str) -> Result<Live> {
    let cells: Vec<&str> = line.trim_end_matches(['\r', '\n']).split('\t').collect();
    let (got, want) = (cells.len(), FIELDS.len());
    if got != want {
        if got < want {
            bail!(
                "inspect line has {got} tab-separated fields, expected {want}: no `{}` field",
                FIELDS[got]
            );
        }
        bail!(
            "inspect line has {got} tab-separated fields, expected {want}: a field after `{}`",
            FIELDS[want - 1]
        );
    }
    let bindings: BTreeMap<String, Vec<Binding>> = cell_or_empty(cells[9], FIELDS[9])?;
    let ports = bindings
        .into_iter()
        .flat_map(|(container, bs)| {
            bs.into_iter().map(move |b| LivePort {
                container: container.clone(),
                host_ip: b.host_ip,
                host_port: b.host_port,
            })
        })
        .collect();
    let mounts: Vec<MountJson> = cell_or_empty(cells[10], FIELDS[10])?;
    let mounts = mounts
        .into_iter()
        .map(|m| LiveMount {
            kind: m.kind,
            source: m.source,
            destination: m.destination,
            rw: m.rw,
        })
        .collect();
    let nets: BTreeMap<String, NetworkJson> = cell_or_empty(cells[11], FIELDS[11])?;
    let networks = nets
        .into_iter()
        .map(|(name, n)| LiveNetwork {
            name,
            ip: n.ip_address,
        })
        .collect();
    Ok(Live {
        image_id: cell(cells[0], FIELDS[0])?,
        entrypoint: cell_or_empty(cells[1], FIELDS[1])?,
        cmd: cell_or_empty(cells[2], FIELDS[2])?,
        user: cell(cells[3], FIELDS[3])?,
        stop_signal: cell(cells[4], FIELDS[4])?,
        restart: cell(cells[5], FIELDS[5])?,
        memory: cell(cells[6], FIELDS[6])?,
        memory_swap: cell(cells[7], FIELDS[7])?,
        shm_size: cell(cells[8], FIELDS[8])?,
        ports,
        mounts,
        networks,
    })
}

/// The live container of `name`.
pub fn live(name: &str) -> Result<Live> {
    let out = sys::output("docker", &["inspect", "--format", INSPECT_FORMAT, name])?;
    parse_inspect(&out)
}

fn port_label(container: &str, host_ip: &str, host_port: &str) -> String {
    format!("{host_ip}:{host_port}->{container}")
}

fn mount_label(kind: &str, source: &str, destination: &str, rw: bool) -> String {
    format!(
        "{kind} {source}->{destination} {}",
        if rw { "rw" } else { "ro" }
    )
}

fn network_label(name: &str, ip: Option<&str>) -> String {
    ip.map_or_else(|| name.to_string(), |ip| format!("{name}@{ip}"))
}

/// A sorted set of labels, or `-` when empty.
fn labels(items: impl Iterator<Item = String>) -> String {
    let set: BTreeSet<String> = items.collect();
    if set.is_empty() {
        return "-".to_string();
    }
    set.into_iter().collect::<Vec<_>>().join(", ")
}

/// A difference line naming both sides, or none when they agree.
fn diff<T>(field: &str, want: &T, have: &T) -> Option<String>
where
    T: PartialEq + std::fmt::Display + ?Sized,
{
    if want == have {
        return None;
    }
    Some(format!("{field}: recorded {want}, live {have}"))
}

/// An argument list as printed: `-` when there is none, and a token holding a space quoted,
/// so the line still shows where the tokens are.
fn argv(items: &[String]) -> String {
    if items.is_empty() {
        return "-".to_string();
    }
    items
        .iter()
        .map(|a| {
            if a.contains(' ') {
                format!("'{a}'")
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `diff` of two argument lists, compared token by token because a joined line loses the
/// token borders: one token `"a b"` and two tokens `"a"`, `"b"` print the same.
fn argv_diff(field: &str, want: &[String], have: &[String]) -> Option<String> {
    if want == have {
        return None;
    }
    Some(format!(
        "{field}: recorded {}, live {}",
        argv(want),
        argv(have)
    ))
}

/// One entry per field the live container differs in, naming both recorded and live values.
/// `entrypoint` and `cmd` are compared token by token and printed joined; ports, mounts and
/// networks are compared as sets, and a network whose record gives no address is compared by
/// name only. A field the container was created without arrives as JSON `null` and is the
/// empty list, so it differs from a record that has one.
pub fn differences(expected: &Expected, live: &Live) -> Vec<String> {
    let want_ports = labels(
        expected
            .ports
            .iter()
            .map(|p| port_label(&p.container, &p.host_ip, &p.host_port)),
    );
    let live_ports = labels(
        live.ports
            .iter()
            .map(|p| port_label(&p.container, &p.host_ip, &p.host_port)),
    );
    let want_mounts = labels(
        expected
            .mounts
            .iter()
            .map(|m| mount_label(&m.r#type, &m.source, &m.destination, m.rw)),
    );
    let live_mounts = labels(
        live.mounts
            .iter()
            .map(|m| mount_label(&m.kind, &m.source, &m.destination, m.rw)),
    );
    let recorded_nets: BTreeMap<&str, Option<&str>> = expected
        .networks
        .iter()
        .map(|n| (n.name.as_str(), n.ip.as_deref()))
        .collect();
    let want_networks = labels(
        expected
            .networks
            .iter()
            .map(|n| network_label(&n.name, n.ip.as_deref())),
    );
    let live_networks = labels(live.networks.iter().map(|n| {
        let fixed = matches!(recorded_nets.get(n.name.as_str()), Some(Some(_)));
        network_label(
            &n.name,
            if fixed && !n.ip.is_empty() {
                Some(n.ip.as_str())
            } else {
                None
            },
        )
    }));
    let mut out = Vec::new();
    out.extend(diff("image_id", &expected.image_id, &live.image_id));
    out.extend(argv_diff(
        "entrypoint",
        &expected.entrypoint,
        &live.entrypoint,
    ));
    out.extend(argv_diff("cmd", &expected.cmd, &live.cmd));
    out.extend(diff("user", &expected.user, &live.user));
    out.extend(diff(
        "stop_signal",
        &expected.stop_signal,
        &live.stop_signal,
    ));
    out.extend(diff("restart", &expected.restart, &live.restart));
    out.extend(diff("memory", &expected.memory, &live.memory));
    out.extend(diff(
        "memory_swap",
        &expected.memory_swap,
        &live.memory_swap,
    ));
    out.extend(diff("shm_size", &expected.shm_size, &live.shm_size));
    out.extend(diff("ports", &want_ports, &live_ports));
    out.extend(diff("mounts", &want_mounts, &live_mounts));
    out.extend(diff("networks", &want_networks, &live_networks));
    out
}

/// `-p host_ip:host_port:container_port`, the protocol kept when it is not tcp.
fn publish_arg(container: &str, host_ip: &str, host_port: &str) -> String {
    format!(
        "{host_ip}:{host_port}:{}",
        container.strip_suffix("/tcp").unwrap_or(container)
    )
}

/// The commands that recreate the recorded container: one `docker run`, then one
/// `docker network connect` per recorded network after the first.
pub fn run_commands(expected: &Expected, env_file: &str) -> Vec<Vec<String>> {
    let mut run: Vec<String> = vec!["docker".to_string(), "run".to_string(), "-d".to_string()];
    for (flag, value) in [
        ("--name", expected.name.clone()),
        ("--restart", expected.restart.clone()),
        ("--user", expected.user.clone()),
        ("--memory", expected.memory.to_string()),
        ("--memory-swap", expected.memory_swap.to_string()),
        ("--shm-size", expected.shm_size.to_string()),
        ("--stop-signal", expected.stop_signal.clone()),
        // Docker's --entrypoint takes one executable; the rest of the entrypoint is an
        // argument, so it goes after the image with the recorded command.
        (
            "--entrypoint",
            expected.entrypoint.first().cloned().unwrap_or_default(),
        ),
    ] {
        run.push(flag.to_string());
        run.push(value);
    }
    for p in &expected.ports {
        run.push("-p".to_string());
        run.push(publish_arg(&p.container, &p.host_ip, &p.host_port));
    }
    for m in &expected.mounts {
        run.push("-v".to_string());
        run.push(format!(
            "{}:{}{}",
            m.source,
            m.destination,
            if m.rw { "" } else { ":ro" }
        ));
    }
    run.push("--env-file".to_string());
    run.push(env_file.to_string());
    if let Some(first) = expected.networks.first() {
        run.push("--network".to_string());
        run.push(first.name.clone());
    }
    run.push(expected.image_ref.clone());
    run.extend(expected.entrypoint.iter().skip(1).cloned());
    run.extend(expected.cmd.iter().cloned());
    let mut out = vec![run];
    for net in expected.networks.iter().skip(1) {
        let mut attach = vec![
            "docker".to_string(),
            "network".to_string(),
            "connect".to_string(),
        ];
        if let Some(ip) = &net.ip {
            attach.push("--ip".to_string());
            attach.push(ip.clone());
        }
        attach.push(net.name.clone());
        attach.push(expected.name.clone());
        out.push(attach);
    }
    out
}

fn shell_quote(arg: &str) -> String {
    let safe = |c: char| {
        c.is_ascii_alphanumeric()
            || matches!(c, '_' | '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-')
    };
    if !arg.is_empty() && arg.chars().all(safe) {
        return arg.to_string();
    }
    format!("'{}'", arg.replace('\'', r"'\''"))
}

/// `writer-run`: print the recorded commands, one per line, and execute nothing.
pub fn print_commands(path: &Path, env_file: &str) -> Result<()> {
    for argv in run_commands(&load_expected(path)?, env_file) {
        println!(
            "{}",
            argv.iter()
                .map(|a| shell_quote(a.as_str()))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    Ok(())
}

/// The record's container name and how the live container differs from it.
pub fn compare(path: &Path) -> Result<(String, Vec<String>)> {
    let expected = load_expected(path)?;
    let diffs = differences(&expected, &live(&expected.name)?);
    Ok((expected.name, diffs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sentinel::{self, AlertState, CheckOut, Event, Finding, Sev};
    use regex::Regex;

    const RECORD: &str =
        include_str!("../../../deploy/ops/nezopt-user/writer-postgres.expected.json");
    const INSPECT: &str = include_str!("../testdata/writer-inspect.txt");

    /// The recorded command line as JSON and as `differences` renders it.
    const CMD: &str = r#"["-D","/var/lib/postgresql/data","-c","max_connections=200","-c","shared_buffers=256MB","-c","hot_standby=on","-c","hot_standby_feedback=on","-c","wal_level=replica","-c","max_wal_senders=8","-c","max_replication_slots=8"]"#;
    const CMD_RECORDED: &str = "-D /var/lib/postgresql/data -c max_connections=200 -c shared_buffers=256MB -c hot_standby=on -c hot_standby_feedback=on -c wal_level=replica -c max_wal_senders=8 -c max_replication_slots=8";
    const PORTS: &str = r#"{"5432/tcp":[{"HostIp":"127.0.0.1","HostPort":"25433"},{"HostIp":"192.168.178.55","HostPort":"25433"}]}"#;
    const PORTS_RECORDED: &str = "127.0.0.1:25433->5432/tcp, 192.168.178.55:25433->5432/tcp";
    const MOUNT_DATA: &str = r#"{"Type":"bind","Source":"/home/nez/data/pokoin-marketplace-postgres-t2/data","Destination":"/var/lib/postgresql/data","Mode":"","RW":true,"Propagation":"rprivate"}"#;
    const MOUNT_RUN: &str = r#"{"Type":"bind","Source":"/home/nez/data/pokoin-marketplace-postgres-t2/run","Destination":"/var/run/postgresql","Mode":"","RW":true,"Propagation":"rprivate"}"#;
    const NETS: &str =
        r#"{"bridge":{"IPAddress":"172.17.0.5"},"pokoin-overflow":{"IPAddress":"172.31.250.10"}}"#;
    const NETS_RECORDED: &str = "bridge, pokoin-overflow@172.31.250.10";
    const IMAGE: &str = "sha256:18cfe3ef5e6815560c98237d6216d1e5119702fb0f3894c8785dd58b8bbe5d73";
    const MOUNTS_RECORDED: &str = "bind /home/nez/data/pokoin-marketplace-postgres-t2/data->/var/lib/postgresql/data rw, \
                                    bind /home/nez/data/pokoin-marketplace-postgres-t2/run->/var/run/postgresql rw";

    fn record() -> Expected {
        serde_json::from_str(RECORD).expect("the committed record parses")
    }

    /// The inspect line of the live container, with one field replaced.
    fn inspect_with(field: &str, value: &str) -> String {
        let idx = FIELDS
            .iter()
            .position(|f| *f == field)
            .expect("a known field");
        let mut cells: Vec<&str> = INSPECT.split('\t').collect();
        assert_eq!(cells.len(), FIELDS.len());
        cells[idx] = value;
        cells.join("\t")
    }

    fn diffs_when(field: &str, value: &str) -> Vec<String> {
        differences(
            &record(),
            &parse_inspect(&inspect_with(field, value)).expect("the mutated inspect line parses"),
        )
    }

    fn mounts_of(items: &[&str]) -> String {
        format!("[{}]", items.join(","))
    }

    #[test]
    fn the_committed_record_holds_the_measured_values() {
        let e = record();
        assert_eq!(
            (
                e.name.as_str(),
                e.image_id.as_str(),
                e.user.as_str(),
                e.stop_signal.as_str(),
                e.restart.as_str()
            ),
            (
                "pokoin-marketplace-postgres-15t",
                IMAGE,
                "1000:1000",
                "SIGINT",
                "unless-stopped"
            )
        );
        assert_eq!(
            (e.memory, e.memory_swap, e.shm_size),
            (4_294_967_296, 4_294_967_296, 67_108_864)
        );
        assert_eq!(e.entrypoint, vec!["postgres".to_string()]);
        assert_eq!(e.cmd.len(), 16);
        assert_eq!(e.ports.len(), 2);
        assert_eq!(e.mounts.len(), 2);
        assert_eq!(e.image_ref, format!("postgres@{IMAGE}"));
        assert_eq!(
            e.networks
                .iter()
                .map(|n| (n.name.as_str(), n.ip.as_deref()))
                .collect::<Vec<_>>(),
            vec![("bridge", None), ("pokoin-overflow", Some("172.31.250.10"))]
        );
    }

    #[test]
    fn a_record_key_that_does_not_exist_is_refused() {
        let text = RECORD.replace("\"shm_size\":", "\"shm_sizes\":");
        assert!(serde_json::from_str::<Expected>(&text).is_err());
    }

    #[test]
    fn the_live_container_of_the_record_has_no_differences() {
        let live = parse_inspect(INSPECT).expect("the inspect fixture parses");
        assert_eq!(live.ports.len(), 2);
        assert_eq!(differences(&record(), &live), Vec::<String>::new());
    }

    #[test]
    fn a_changed_command_pair_is_a_difference() {
        let cmd = CMD.replace("max_connections=200", "max_connections=100");
        let want = "-D /var/lib/postgresql/data -c max_connections=100 -c shared_buffers=256MB -c hot_standby=on \
                    -c hot_standby_feedback=on -c wal_level=replica -c max_wal_senders=8 -c max_replication_slots=8";
        assert_eq!(
            diffs_when("cmd", &cmd),
            vec![format!("cmd: recorded {CMD_RECORDED}, live {want}")]
        );
    }

    #[test]
    fn a_missing_command_pair_is_a_difference() {
        let cmd = CMD.replace(r#""-c","hot_standby=on","#, "");
        let want = "-D /var/lib/postgresql/data -c max_connections=200 -c shared_buffers=256MB -c hot_standby_feedback=on \
                    -c wal_level=replica -c max_wal_senders=8 -c max_replication_slots=8";
        assert_eq!(
            diffs_when("cmd", &cmd),
            vec![format!("cmd: recorded {CMD_RECORDED}, live {want}")]
        );
    }

    #[test]
    fn a_command_is_compared_token_by_token_not_as_its_joined_line() {
        // Merging the first two recorded tokens leaves a command that joins back to exactly
        // the recorded line, so comparing the joined lines would miss it.
        let mut tokens = record().cmd;
        let first = tokens.remove(0);
        let merged = format!("{first} {}", tokens[0]);
        tokens[0] = merged;
        assert_eq!(tokens.join(" "), CMD_RECORDED);
        let got = diffs_when("cmd", &format!(r#"["{}"]"#, tokens.join("\",\"")));
        let shown = format!("cmd: recorded {CMD_RECORDED}, live ");
        assert_eq!(
            got.len(),
            1,
            "the merged command is one difference: {got:?}"
        );
        assert!(got[0].starts_with(&shown), "{}", got[0]);
        assert!(
            got[0][shown.len()..].starts_with("'-D /var/lib/postgresql/data'"),
            "the printed line still shows the token borders: {}",
            got[0]
        );
    }

    #[test]
    fn a_different_image_is_a_difference() {
        let other = "\"sha256:0000000000000000000000000000000000000000000000000000000000000000\"";
        assert_eq!(
            diffs_when("image_id", other),
            vec![format!("image_id: recorded {IMAGE}, live sha256:0000000000000000000000000000000000000000000000000000000000000000")]
        );
    }

    #[test]
    fn a_different_host_port_is_a_difference() {
        let ports = PORTS.replace("25433", "25432");
        let want = "127.0.0.1:25432->5432/tcp, 192.168.178.55:25432->5432/tcp";
        assert_eq!(
            diffs_when("ports", &ports),
            vec![format!("ports: recorded {PORTS_RECORDED}, live {want}")]
        );
    }

    #[test]
    fn an_extra_live_port_is_a_difference() {
        let ports = PORTS.replace("}]}", r#"},{"HostIp":"10.0.0.1","HostPort":"25444"}]}"#);
        let want =
            "10.0.0.1:25444->5432/tcp, 127.0.0.1:25433->5432/tcp, 192.168.178.55:25433->5432/tcp";
        assert_eq!(
            diffs_when("ports", &ports),
            vec![format!("ports: recorded {PORTS_RECORDED}, live {want}")]
        );
    }

    #[test]
    fn a_missing_mount_is_a_difference() {
        let got = diffs_when("mounts", &mounts_of(&[MOUNT_DATA]));
        let want =
            "bind /home/nez/data/pokoin-marketplace-postgres-t2/data->/var/lib/postgresql/data rw";
        assert_eq!(
            got,
            vec![format!("mounts: recorded {MOUNTS_RECORDED}, live {want}")]
        );
    }

    #[test]
    fn a_read_only_mount_is_a_difference() {
        let run_ro = MOUNT_RUN.replace("\"RW\":true", "\"RW\":false");
        let got = diffs_when("mounts", &mounts_of(&[MOUNT_DATA, run_ro.as_str()]));
        let want = "bind /home/nez/data/pokoin-marketplace-postgres-t2/data->/var/lib/postgresql/data rw, \
                    bind /home/nez/data/pokoin-marketplace-postgres-t2/run->/var/run/postgresql ro";
        assert_eq!(
            got,
            vec![format!("mounts: recorded {MOUNTS_RECORDED}, live {want}")]
        );
    }

    #[test]
    fn no_memory_limit_is_a_difference() {
        assert_eq!(
            diffs_when("memory", "0"),
            vec![format!("memory: recorded {}, live 0", record().memory)]
        );
        assert_eq!(
            diffs_when("memory_swap", "0"),
            vec![format!(
                "memory_swap: recorded {}, live 0",
                record().memory_swap
            )]
        );
    }

    #[test]
    fn a_missing_network_is_a_difference() {
        let got = diffs_when("networks", r#"{"bridge":{"IPAddress":"172.17.0.5"}}"#);
        assert_eq!(
            got,
            vec![format!("networks: recorded {NETS_RECORDED}, live bridge")]
        );
    }

    #[test]
    fn a_fixed_address_that_moved_is_a_difference() {
        let got = diffs_when("networks", &NETS.replace("172.31.250.10", "172.31.250.99"));
        let want = "bridge, pokoin-overflow@172.31.250.99";
        assert_eq!(
            got,
            vec![format!("networks: recorded {NETS_RECORDED}, live {want}")]
        );
    }

    #[test]
    fn a_docker_assigned_bridge_address_is_not_a_difference() {
        assert!(diffs_when("networks", &NETS.replace("172.17.0.5", "10.4.3.2")).is_empty());
        assert!(diffs_when(
            "networks",
            r#"{"bridge":{"IPAddress":""},"pokoin-overflow":{"IPAddress":"172.31.250.10"}}"#
        )
        .is_empty());
    }

    #[test]
    fn the_inspect_template_never_names_the_environment() {
        assert!(!INSPECT_FORMAT.contains("Env"));
        assert_eq!(INSPECT_FORMAT.matches('\t').count(), FIELDS.len() - 1);
    }

    #[test]
    fn a_short_inspect_line_names_the_field_that_is_missing() {
        let err = parse_inspect("\"sha256:1\"\t[\"postgres\"]")
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            "inspect line has 2 tab-separated fields, expected 12: no `cmd` field"
        );
        let err = parse_inspect(&format!("{INSPECT}\t\"extra\""))
            .unwrap_err()
            .to_string();
        assert!(err.contains("a field after `networks`"), "{err}");
    }

    #[test]
    fn a_field_that_is_not_json_names_its_field() {
        let err = parse_inspect(&inspect_with("shm_size", "64MB"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("inspect field `shm_size`"), "{err}");
        let err = parse_inspect(&inspect_with("cmd", r#"["-D",]"#))
            .unwrap_err()
            .to_string();
        assert!(err.contains("inspect field `cmd`"), "{err}");
        let live = parse_inspect(&inspect_with("cmd", r#"["-D"]"#)).unwrap();
        assert_eq!(live.cmd, vec!["-D".to_string()]);
    }

    #[test]
    fn a_null_command_is_the_recorded_command_missing() {
        assert_eq!(
            diffs_when("cmd", "null"),
            vec![format!("cmd: recorded {CMD_RECORDED}, live -")]
        );
    }

    #[test]
    fn a_null_entrypoint_is_the_recorded_entrypoint_missing() {
        assert_eq!(
            diffs_when("entrypoint", "null"),
            vec!["entrypoint: recorded postgres, live -".to_string()]
        );
    }

    #[test]
    fn null_port_bindings_are_the_recorded_ports_missing() {
        assert_eq!(
            diffs_when("ports", "null"),
            vec![format!("ports: recorded {PORTS_RECORDED}, live -")]
        );
    }

    #[test]
    fn null_mounts_or_networks_are_the_recorded_ones_missing() {
        assert_eq!(
            diffs_when("mounts", "null"),
            vec![format!("mounts: recorded {MOUNTS_RECORDED}, live -")]
        );
        assert_eq!(
            diffs_when("networks", "null"),
            vec![format!("networks: recorded {NETS_RECORDED}, live -")]
        );
    }

    #[test]
    fn the_recorded_run_is_the_command_an_operator_types() {
        let env_file = "/x/writer.env";
        let got = run_commands(&record(), env_file);
        let want: Vec<Vec<String>> = RUN
            .iter()
            .map(|argv| argv.iter().map(|a| a.to_string()).collect())
            .collect();
        assert_eq!(got, want);
        assert_eq!(
            got[0]
                .iter()
                .map(|a| shell_quote(a.as_str()))
                .collect::<Vec<_>>()
                .join(" "),
            format!("docker run -d --name pokoin-marketplace-postgres-15t --restart unless-stopped --user 1000:1000 \
                     --memory 4294967296 --memory-swap 4294967296 --shm-size 67108864 --stop-signal SIGINT \
                     --entrypoint postgres -p 127.0.0.1:25433:5432 -p 192.168.178.55:25433:5432 \
                     -v /home/nez/data/pokoin-marketplace-postgres-t2/data:/var/lib/postgresql/data \
                     -v /home/nez/data/pokoin-marketplace-postgres-t2/run:/var/run/postgresql \
                     --env-file {env_file} --network bridge postgres@{IMAGE} {CMD_RECORDED}")
        );
    }

    /// `run_commands` of the committed record with env file `/x/writer.env`.
    const RUN: &[&[&str]] = &[
        &[
            "docker",
            "run",
            "-d",
            "--name",
            "pokoin-marketplace-postgres-15t",
            "--restart",
            "unless-stopped",
            "--user",
            "1000:1000",
            "--memory",
            "4294967296",
            "--memory-swap",
            "4294967296",
            "--shm-size",
            "67108864",
            "--stop-signal",
            "SIGINT",
            "--entrypoint",
            "postgres",
            "-p",
            "127.0.0.1:25433:5432",
            "-p",
            "192.168.178.55:25433:5432",
            "-v",
            "/home/nez/data/pokoin-marketplace-postgres-t2/data:/var/lib/postgresql/data",
            "-v",
            "/home/nez/data/pokoin-marketplace-postgres-t2/run:/var/run/postgresql",
            "--env-file",
            "/x/writer.env",
            "--network",
            "bridge",
            "postgres@sha256:18cfe3ef5e6815560c98237d6216d1e5119702fb0f3894c8785dd58b8bbe5d73",
            "-D",
            "/var/lib/postgresql/data",
            "-c",
            "max_connections=200",
            "-c",
            "shared_buffers=256MB",
            "-c",
            "hot_standby=on",
            "-c",
            "hot_standby_feedback=on",
            "-c",
            "wal_level=replica",
            "-c",
            "max_wal_senders=8",
            "-c",
            "max_replication_slots=8",
        ],
        &[
            "docker",
            "network",
            "connect",
            "--ip",
            "172.31.250.10",
            "pokoin-overflow",
            "pokoin-marketplace-postgres-15t",
        ],
    ];

    #[test]
    fn a_read_only_mount_and_an_unassigned_network_in_the_run() {
        let mut e = record();
        e.mounts[1].rw = false;
        e.networks[1].ip = None;
        let got = run_commands(&e, "<ENV_FILE>");
        let spec = "/home/nez/data/pokoin-marketplace-postgres-t2/run:/var/run/postgresql:ro";
        let at = got[0]
            .iter()
            .position(|a| a == spec)
            .expect("the read-only mount is printed as its own -v argument");
        assert_eq!(got[0][at - 1], "-v");
        let want = [
            "docker",
            "network",
            "connect",
            "pokoin-overflow",
            "pokoin-marketplace-postgres-15t",
        ];
        assert_eq!(
            got[1],
            want.iter().map(|s| s.to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn only_the_first_entrypoint_token_is_the_flag_value() {
        let mut e = record();
        e.entrypoint = vec!["docker-entrypoint.sh".to_string(), "postgres".to_string()];
        let got = run_commands(&e, "/x/writer.env");
        let at = got[0]
            .iter()
            .position(|a| a == "--entrypoint")
            .expect("the entrypoint flag is printed");
        assert_eq!(got[0][at + 1], "docker-entrypoint.sh");
        let image = got[0]
            .iter()
            .position(|a| a == &e.image_ref)
            .expect("the image is printed");
        let mut want = vec!["postgres".to_string()];
        want.extend(e.cmd.iter().cloned());
        assert_eq!(&got[0][image + 1..], &want[..]);
    }

    #[test]
    fn shell_quoting_keeps_an_operator_command_readable() {
        assert_eq!(shell_quote("--memory"), "--memory");
        assert_eq!(shell_quote("127.0.0.1:25433:5432"), "127.0.0.1:25433:5432");
        assert_eq!(shell_quote("max_connections=200"), "max_connections=200");
        assert_eq!(shell_quote("<ENV_FILE>"), "'<ENV_FILE>'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn record_path_defaults_to_the_host_file() {
        assert_eq!(record_path(None), env::home().join(DEFAULT_RECORD));
        assert_eq!(
            record_path(Some(Path::new("/srv/writer.json"))),
            PathBuf::from("/srv/writer.json")
        );
    }

    /// 2026-12-05, the same hour `pods.rs` uses.
    const NOW: i64 = 1_794_916_800;
    const REMIND: i64 = 6 * 3600;
    /// What `POKOIN_SENTINEL_IMMEDIATE` holds on nezopt today.
    const PODS_ONLY: &str = r"^pods\.(no-ready|restarted|over-memory)";

    fn routed(
        prev: &BTreeMap<String, AlertState>,
        findings: Vec<Finding>,
        now: i64,
        re: &Regex,
    ) -> (Vec<Event>, Vec<Event>) {
        let outs = [CheckOut {
            prefix: "writer-run",
            findings,
            complete: true,
        }];
        let (next, events) = sentinel::plan(prev, &outs, now, REMIND);
        let (mail, digest) = sentinel::split_events(&events, prev, Some(re));
        assert_eq!(next.len(), 1, "the run leaves the alert behind");
        (mail, digest)
    }

    #[test]
    fn a_writer_run_alert_waits_for_the_digest_until_immediate_names_it() {
        let key = format!("writer-run.{}", record().name);
        let detail = format!("memory: recorded {}, live 0", record().memory);
        let finding = Finding::new(key.clone(), Sev::Crit, detail.clone(), 1);
        let pods = Regex::new(PODS_ONLY).unwrap();
        let (mail, digest) = routed(&BTreeMap::new(), vec![finding.clone()], NOW, &pods);
        assert!(
            mail.is_empty(),
            "the pod regex alone does not mail the writer run"
        );
        assert_eq!(
            digest.iter().map(|e| e.key.clone()).collect::<Vec<_>>(),
            vec![key.clone()]
        );
        let both = Regex::new(&format!("{PODS_ONLY}|^writer-run\\.")).unwrap();
        let (mail, digest) = routed(&BTreeMap::new(), vec![finding], NOW, &both);
        assert_eq!(
            mail.iter().map(|e| e.key.clone()).collect::<Vec<_>>(),
            vec![key]
        );
        assert!(
            digest.is_empty(),
            "a mailed event is not also a digest line"
        );
        assert_eq!(mail[0].detail, detail);
    }
}
