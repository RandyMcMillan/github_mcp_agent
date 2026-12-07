//! Agent-to-agent messaging over the c-ipfs gossipsub buses (libp2p pubsub),
//! driven by the published `cipfs-sys` FFI. No LLM, no GitHub token — just a
//! short-lived online c-ipfs node per invocation.
//!
//! All subcommands share the same I/O contract as `call`: JSON on stdout,
//! progress on stderr, exit 0 success / 1 errors (usage errors are clap's 2).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use clap::{Args, Subcommand};
use serde_json::json;

use crate::cipfs;

/// Default dogfood topic.
const DEFAULT_TOPIC: &str = "gnostr-mcp-agent";

#[derive(Args)]
#[command(arg_required_else_help = true)]
pub struct CommsArgs {
    #[command(subcommand)]
    pub command: CommsCommand,
}

#[derive(Subcommand)]
pub enum CommsCommand {
    /// Boot the node, print peer id + listening addrs as JSON, exit
    Id(CommsNodeOpts),
    /// Publish a message to a pubsub topic
    Pub(Box<CommsPubArgs>),
    /// Subscribe to a topic; received messages stream to stdout as JSON lines
    Sub(Box<CommsSubArgs>),
    /// Print the topic's pubsub mesh peers as a JSON array
    Peers(Box<CommsPeersArgs>),
}

/// Shared node options for every comms subcommand.
#[derive(Args, Clone)]
pub struct CommsNodeOpts {
    /// c-ipfs repo path for the comms node (or GNOSTR_COMMS_REPO)
    #[arg(long)]
    pub repo_path: Option<PathBuf>,

    /// Multiaddr of a peer to dial, repeatable (or GNOSTR_CONNECT, comma-separated)
    #[arg(long = "connect")]
    pub connect: Vec<String>,
}

#[derive(Args)]
pub struct CommsPubArgs {
    #[command(flatten)]
    pub node: CommsNodeOpts,

    /// Topic to publish on (or GNOSTR_TOPIC; default gnostr-mcp-agent)
    #[arg(long)]
    pub topic: Option<String>,

    /// Message text to publish
    #[arg(long)]
    pub message: String,

    /// Max ms to wait for a non-empty gossipsub mesh before publishing anyway
    #[arg(long, default_value_t = 8000)]
    pub settle_ms: u64,
}

#[derive(Args)]
pub struct CommsSubArgs {
    #[command(flatten)]
    pub node: CommsNodeOpts,

    /// Topic to subscribe to (or GNOSTR_TOPIC; default gnostr-mcp-agent)
    #[arg(long)]
    pub topic: Option<String>,

    /// Stop after N messages (default: run until Ctrl-C)
    #[arg(long)]
    pub count: Option<u64>,
}

#[derive(Args)]
pub struct CommsPeersArgs {
    #[command(flatten)]
    pub node: CommsNodeOpts,

    /// Topic to inspect (or GNOSTR_TOPIC; default gnostr-mcp-agent)
    #[arg(long)]
    pub topic: Option<String>,
}

/// Entry point for the `comms` subcommand. Blocking — run via
/// `tokio::task::spawn_blocking` so the async runtime stays responsive.
pub fn run(cmd: CommsArgs) -> Result<i32> {
    match cmd.command {
        CommsCommand::Id(opts) => cmd_id(&opts),
        CommsCommand::Pub(args) => cmd_pub(*args),
        CommsCommand::Sub(args) => cmd_sub(*args),
        CommsCommand::Peers(args) => cmd_peers(*args),
    }
}

/// Topic resolution: flag → GNOSTR_TOPIC → dogfood default.
fn topic(flag: Option<&str>) -> String {
    flag.map(str::to_string)
        .or_else(|| std::env::var("GNOSTR_TOPIC").ok())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_TOPIC.to_string())
}

/// Repo path resolution: flag → GNOSTR_COMMS_REPO → ~/.gnostr-mcp-agent/comms-repo.
fn repo_path(flag: Option<&PathBuf>) -> Result<PathBuf> {
    if let Some(p) = flag {
        return Ok(p.clone());
    }
    if let Ok(p) = std::env::var("GNOSTR_COMMS_REPO")
        && !p.is_empty()
    {
        return Ok(PathBuf::from(p));
    }
    let home = directories::BaseDirs::new()
        .map(|b| b.home_dir().to_path_buf())
        .ok_or_else(|| anyhow::anyhow!("cannot resolve home directory; pass --repo-path"))?;
    Ok(home.join(".gnostr-mcp-agent").join("comms-repo"))
}

/// Connect addrs: repeatable flag, plus GNOSTR_CONNECT comma-separated.
fn connect_addrs(opts: &CommsNodeOpts) -> Vec<String> {
    let mut addrs: Vec<String> = opts.connect.clone();
    if let Ok(env) = std::env::var("GNOSTR_CONNECT")
        && !env.trim().is_empty()
    {
        addrs.extend(env.split(',').map(str::trim).map(str::to_string));
    }
    addrs
}

/// Pick a free localhost port in [20000, 60999] (best-effort probe).
fn free_port() -> Option<u16> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .subsec_nanos();
    for i in 0..20u32 {
        let port = 20000u16 + ((nanos.wrapping_add(i * 7919)) % 41000) as u16;
        if std::net::TcpListener::bind(("0.0.0.0", port)).is_ok() {
            return Some(port);
        }
    }
    None
}

/// Initialize a fresh comms repo on a random high swarm port so multiple
/// comms nodes can coexist on one host (the default tcp/4001 collides, and
/// the swarm listener sets SO_REUSEPORT, making collisions nondeterministic).
/// Existing repos are used as-is.
fn init_comms_repo(repo: &std::path::Path) -> Result<()> {
    if repo.join("config").exists() {
        return Ok(());
    }
    let swarm_port = free_port().unwrap_or(4001);
    let api_port = free_port().unwrap_or(0);
    cipfs::init_repo_with_ports(repo, swarm_port, api_port)?;
    eprintln!("🛠️  Initialized repo (swarm tcp/{swarm_port})");
    Ok(())
}

/// Boot the shared online node: init repo if needed, start, dial peers.
fn boot_node(opts: &CommsNodeOpts) -> Result<cipfs::Node> {
    let repo = repo_path(opts.repo_path.as_ref())?;
    eprintln!("🌐 c-ipfs comms node (libipfs {})", cipfs::version());
    eprintln!("📂 Repo: {}", repo.display());
    if let Some(parent) = repo.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    // Hold stdout silenced across repo init + node start (the C side prints
    // its banner to stdout) and flush C stdio before restoring. The v2
    // protocol logger (multistream/noise/yamux INFO) is redirected for the
    // rest of the process lifetime.
    let quiet = cipfs::StdoutSilencer::silence();
    cipfs::silence_v2_logger();
    init_comms_repo(&repo)?;
    let node = cipfs::Node::start(&repo, true)?;
    cipfs::flush_c_streams();
    drop(quiet);
    eprintln!("🆔 Peer: {}", node.peer_id()?);
    for addr in connect_addrs(opts) {
        eprintln!("🔌 Dialing {addr}…");
        if let Err(e) = node.connect(&addr) {
            eprintln!("   ⚠️  {e}");
        }
    }
    Ok(node)
}

fn cmd_id(opts: &CommsNodeOpts) -> Result<i32> {
    let node = boot_node(opts)?;
    let peer_id = node.peer_id()?;
    let addrs = node.listening_addrs()?;
    // Copy-paste --connect candidates: loopback substitution + /p2p/ suffix.
    let connect_addrs: Vec<String> = addrs
        .iter()
        .map(|a| {
            let a = a
                .replace("/ip4/0.0.0.0/", "/ip4/127.0.0.1/")
                .replace("/ip6/::/", "/ip6/::1/");
            format!("{a}/p2p/{peer_id}")
        })
        .collect();
    println!(
        "{}",
        json!({
            "peer_id": peer_id,
            "listening_addrs": addrs,
            "connect_addrs": connect_addrs,
            "version": cipfs::version(),
        })
    );
    Ok(0)
}

fn cmd_pub(args: CommsPubArgs) -> Result<i32> {
    let topic = topic(args.topic.as_deref());
    let node = boot_node(&args.node)?;

    // Gossipsub needs an established mesh to propagate; give peers a moment.
    let deadline = Instant::now() + Duration::from_millis(args.settle_ms);
    let mut peers = node.pubsub_peers(&topic)?;
    while peers.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(500));
        peers = node.pubsub_peers(&topic)?;
    }
    if peers.is_empty() {
        eprintln!(
            "⚠️  no mesh peers on '{topic}' after {}ms — message may not propagate",
            args.settle_ms
        );
    } else {
        eprintln!("🕸️  {} mesh peer(s) on '{topic}'", peers.len());
    }

    node.pubsub_publish(&topic, args.message.as_bytes())?;
    eprintln!("📤 Published {} bytes on '{topic}'", args.message.len());
    println!(
        "{}",
        json!({ "topic": topic, "published": true, "mesh_peers": peers.len() })
    );
    Ok(0)
}

fn cmd_sub(args: CommsSubArgs) -> Result<i32> {
    let topic = topic(args.topic.as_deref());
    let node = boot_node(&args.node)?;
    // Declare the node before the subscription so the sub drops first.
    let sub = node.pubsub_subscribe(&topic)?;
    eprintln!(
        "👂 Listening on '{topic}' — messages stream as JSON lines{}",
        match args.count {
            Some(n) => format!(" (stop after {n})"),
            None => " (Ctrl-C to stop)".to_string(),
        }
    );

    // Ctrl-C watcher on its own tiny runtime (this thread is blocking).
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            if let Ok(rt) = rt {
                rt.block_on(async {
                    let _ = tokio::signal::ctrl_c().await;
                });
            }
            stop.store(true, Ordering::SeqCst);
        });
    }

    let mut received: u64 = 0;
    while !stop.load(Ordering::SeqCst) {
        if let Some((data, from)) = sub.next(1000)? {
            received += 1;
            let line = json!({
                "from": from.unwrap_or_else(|| "unknown".to_string()),
                "data": String::from_utf8_lossy(&data),
            });
            println!("{line}");
            use std::io::Write as _;
            std::io::stdout().flush()?;
            if args.count.is_some_and(|n| received >= n) {
                break;
            }
        }
    }
    eprintln!("✅ Received {received} message(s) on '{topic}'");
    let _ = sub.unsubscribe();
    Ok(0)
}

fn cmd_peers(args: CommsPeersArgs) -> Result<i32> {
    let topic = topic(args.topic.as_deref());
    let node = boot_node(&args.node)?;
    let peers = node.pubsub_peers(&topic)?;
    eprintln!("🕸️  {} mesh peer(s) on '{topic}'", peers.len());
    println!("{}", serde_json::to_string(&peers)?);
    Ok(0)
}
