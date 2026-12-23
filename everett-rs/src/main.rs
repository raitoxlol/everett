use clap::{CommandFactory, Parser, Subcommand};

#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

use everett::cli;

const EVENT_KINDS: &[&str] = &["done", "blocked", "needs-input", "info"];
const SCOPES: &[&str] = &["global", "project"];
const HARNESSES: &[&str] = everett::harness::ALL;

const HELP: &str = r#"Usage: everett [OPTIONS] [COMMAND]

  everett setup                 Configure agents or check setup
  everett ls                    Find a session and copy its address
  everett send "Review this" --to SESSION --mode inbox --dry-run
  everett status [MESSAGE_ID]   See delivery states or read a reply
  everett inbox                 Read messages or reply

Remove --dry-run to queue. Omit --mode inbox to allow a live agent turn.

  events    View or post updates and subscribe
  memory    Learn, recall and manage shared knowledge
  account   Sign in or manage devices
  connect   Run MCP or manage remote connections

Run everett <command> --help for actions and options.
{options}
"#;

#[test]
fn public_commands() {
    let command = Cli::command();
    let names: Vec<_> = command.get_subcommands().filter(|c| !c.is_hide_set()).map(|c| c.get_name()).collect();
    assert_eq!(names, ["setup", "ls", "send", "status", "inbox", "events", "memory", "account", "connect"]);
    for name in names {
        assert!(HELP.split_whitespace().any(|word| word == name));
    }
}

#[test]
fn device_options_before_revoke_still_parse() {
    for options in [&["--json"][..], &["--hours", "3"]] {
        let mut args = vec!["everett".into(), "devices".into()];
        args.extend(options.iter().chain(&["revoke", "example"]).map(std::ffi::OsString::from));
        migrate(&mut args);
        let cli = Cli::try_parse_from(args).unwrap();
        assert!(matches!(cli.cmd, Some(Cmd::Account(AccountCmd::Devices {
            action: Some(Devices::Revoke { device_id }), ..
        })) if device_id == "example"));
    }
}

#[derive(Parser)]
#[command(name = "everett", help_template = HELP, version = env!("CARGO_PKG_VERSION"), long_version = concat!(env!("CARGO_PKG_VERSION"), "\nrevision: ", env!("EVERETT_BUILD_REVISION"), "\ndirty: ", env!("EVERETT_BUILD_DIRTY")), about = "See and reach parallel coding-agent sessions.")]
struct Cli {
    /// session look-back window in hours
    #[arg(long, global = true, default_value_t = everett::registry::DEFAULT_HOURS)]
    hours: f64,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// configure local agents or check an installation
    #[command(args_conflicts_with_subcommands = true)]
    Setup {
        #[command(subcommand)]
        action: Option<SetupCmd>,
        /// apply validated choices from a website setup guide
        #[arg(long, value_name = "TOKEN", allow_hyphen_values = true)]
        handoff: Option<String>,
        /// inspect a handoff without writing files (requires --handoff)
        #[arg(long)]
        handoff_preview: bool,
        /// non-interactive: apply the defaults without prompting
        #[arg(long)]
        yes: bool,
        /// backfill span in days, 1-30 (default 3)
        #[arg(long)]
        span_days: Option<i64>,
        /// skip generating backfill cards
        #[arg(long)]
        no_backfill: bool,
        /// skip registering the MCP server
        #[arg(long)]
        no_mcp: bool,
        /// --yes mode: read a Jev key from this env var and save it
        #[arg(long)]
        jev_key_env: Option<String>,
        /// --yes mode: also schedule nightly `everett memory trunk merge` via launchd
        #[arg(long)]
        schedule_merge: bool,
    },
    /// list recent sessions with exact --to addresses for everett send
    #[command(args_conflicts_with_subcommands = true)]
    Ls {
        #[command(subcommand)]
        action: Option<LsCmd>,
        /// list only this paired device (local listing is unchanged by default)
        #[arg(long)]
        peer: Option<String>,
        #[arg(long)]
        json: bool,
        /// include automated runs
        #[arg(long)]
        all: bool,
        #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(HARNESSES.to_vec()))]
        harness: Option<String>,
    },
    /// send a request and print its receipt or reply
    Send(cli::SendArgs),
    /// list sent requests, or show pickup and replies for one message
    Status {
        message_id: Option<String>,
        /// check a remote message and import any SSH reply
        #[arg(long, requires = "message_id", conflicts_with_all = ["retry", "to"])]
        peer: Option<String>,
        /// filter the list by exact recipient session ID
        #[arg(long, conflicts_with = "message_id")]
        to: Option<String>,
        /// nudge T3 again for this queued request
        #[arg(long, requires = "message_id")]
        retry: bool,
        #[arg(long)]
        json: bool,
    },
    /// read waiting messages or reply to one
    #[command(args_conflicts_with_subcommands = true)]
    Inbox {
        #[command(subcommand)]
        action: Option<InboxCmd>,
        #[command(flatten)]
        options: cli::InboxArgs,
    },
    /// recent events across sessions
    #[command(args_conflicts_with_subcommands = true)]
    Events {
        #[command(subcommand)]
        action: Option<EventsCmd>,
        /// window like 30m, 24h, 7d (default 24h)
        #[arg(long, default_value = "24h")]
        since: String,
        /// only this session (id prefix)
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
        /// also run the blocked-too-long escalation now
        #[arg(long)]
        check: bool,
    },
    /// learn, recall and manage shared knowledge
    #[command(subcommand)]
    Memory(MemoryCmd),
    /// sign in or manage devices
    #[command(subcommand)]
    Account(AccountCmd),
    /// run MCP or manage remote connections
    #[command(subcommand)]
    Connect(ConnectCmd),
    #[command(hide = true)]
    GatewayWorker,
    /// internal: harness hook entry points (installed by `everett setup hooks`)
    #[command(hide = true)]
    Hook {
        stem: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

#[derive(Subcommand)]
enum SetupCmd {
    /// check stores, hooks, cards, and router
    Doctor,
    /// check for a newer Everett, or install it with --apply
    ///
    /// Installs only the latest official release, checks its checksum, keeps the
    /// current version for --rollback, and points Everett's own hooks and MCP
    /// registrations at the updated install.
    Update {
        /// install the latest release
        #[arg(long)]
        apply: bool,
        /// put the previous version back
        #[arg(long, conflicts_with_all = ["apply", "auto"])]
        rollback: bool,
        /// check once a day and install new releases (off by default)
        #[arg(long, value_name = "on|off", value_parser = ["on", "off"], conflicts_with = "apply")]
        auto: Option<String>,
        #[arg(long, hide = true, conflicts_with_all = ["apply", "rollback", "auto"])]
        background: bool,
        #[arg(long)]
        json: bool,
    },
    /// print (or --apply) the harness hook registrations
    Hooks(cli::InstallArgs),
    /// print (or --apply) the MCP server registration
    Mcp {
        #[command(flatten)]
        options: cli::InstallArgs,
        /// print the ~/.hermes/config.yaml entry (not applied automatically)
        #[arg(long)]
        hermes: bool,
        /// with --apply: refresh a stale or disabled Everett registration
        #[arg(long)]
        repair: bool,
    },
    /// remove Everett from your agents' settings (dry run unless --apply)
    ///
    /// The default is a dry run that changes nothing. With --apply, each file is
    /// backed up and only the hooks, MCP servers and extensions Everett writes are
    /// removed. Your own entries, ~/.everett and the everett binary are kept.
    /// Anything that cannot be edited safely is listed for you to do by hand.
    Uninstall {
        /// back up, then remove Everett's registrations
        #[arg(long)]
        apply: bool,
    },
    /// test a local wake by sending a ping and checking for a reply
    Wake {
        #[arg(long, value_name = "SESSION")]
        to: String,
        #[arg(long, default_value_t = 120.0)]
        timeout: f64,
        #[arg(long)]
        json: bool,
        /// resolve the target and transport without sending anything
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
enum LsCmd {
    /// pick the session a request belongs to (prints, never sends)
    Route {
        text: String,
        #[arg(long)]
        json: bool,
        #[arg(long, value_parser = cli::ROUTERS)]
        router: Option<String>,
    },
    /// open a read-only local dashboard in your browser
    Dashboard {
        /// loopback port
        #[arg(long, default_value_t = 7347)]
        port: u16,
        /// print the URL without opening a browser
        #[arg(long)]
        no_open: bool,
    },
    /// Read recent T3 thread or local session messages as JSON
    Read {
        #[arg(required_unless_present = "session", conflicts_with = "session")]
        thread: Option<String>,
        /// Local Everett session ID or unambiguous prefix
        #[arg(long)]
        session: Option<String>,
        #[arg(long, default_value_t = 10)]
        messages: usize,
    },
    /// List T3 threads as JSON, optionally filtered by project
    Threads {
        #[arg(long)]
        project: Option<String>,
    },
    /// Print the control capability matrix as JSON or Markdown
    Capabilities {
        /// Restrict output to one harness
        #[arg(long)]
        harness: Option<String>,
        /// Render the committed Markdown document
        #[arg(long)]
        markdown: bool,
    },
    /// show card coverage across recent sessions
    Cards {
        /// rewrite existing auto cards with the current builder
        #[arg(long)]
        regenerate_auto: bool,
        /// with --regenerate-auto: report what would change, write nothing
        #[arg(long)]
        dry_run: bool,
        /// with --regenerate-auto: look-back window (default: the global --hours)
        #[arg(long)]
        hours: Option<f64>,
    },
    /// find skills across agents
    Skills {
        /// print this skill's instructions instead of listing
        #[arg(long)]
        get: Option<String>,
        /// only skills from this source (claude, codex, agents, devin, hermes, claude-plugins, devin-plugins, project, extra)
        #[arg(long)]
        source: Option<String>,
        /// print the one skill that fits this task, or nothing
        #[arg(long = "match", value_name = "TASK")]
        task: Option<String>,
        /// list the few skills named up front in this project
        #[arg(long)]
        shortlist: bool,
        /// filter the list by name or description
        query: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum InboxCmd {
    /// answer an Everett inbox message (goes to the sender's inbox)
    Reply { id: String, text: String },
}

#[derive(Subcommand)]
enum EventsCmd {
    /// record what this session is doing: done, blocked, needs-input, info
    Post {
        #[arg(value_parser = clap::builder::PossibleValuesParser::new(EVENT_KINDS.to_vec()))]
        kind: String,
        message: String,
        #[arg(long)]
        project: Option<String>,
        /// default: the calling session
        #[arg(long)]
        session: Option<String>,
    },
    /// get events from a session or project in your inbox
    Subscribe {
        /// session id prefix or name, project name, project:<name>, or *
        target: String,
        /// subscriber session (default: the calling session)
        #[arg(long = "as")]
        as_: Option<String>,
        /// unsubscribe
        #[arg(long)]
        remove: bool,
    },
}

#[derive(Subcommand)]
enum MemoryCmd {
    /// save a fact for future sessions
    Learn {
        fact: String,
        /// Keep the fact searchable locally for this many seconds (1 to 31536000).
        #[arg(long)]
        ttl_seconds: Option<u64>,
        #[arg(long)]
        project: Option<String>,
        #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(SCOPES.to_vec()))]
        scope: Option<String>,
        /// Stable name for a fact that changes, such as user.editor; a new value replaces the old one in memory search
        #[arg(long)]
        key: Option<String>,
    },
    /// find learned facts
    Recall {
        query: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(SCOPES.to_vec()))]
        scope: Option<String>,
        /// Maximum results (1 to 50)
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=50), default_value_t = 5)]
        limit: u8,
        /// Print the result object on one line
        #[arg(long)]
        json: bool,
        /// Show each memory's score and ranking detail
        #[arg(long)]
        explain: bool,
    },
    /// show or search local core memory, locate its file, or list merge history
    Core {
        #[command(subcommand)]
        action: Option<CoreCmd>,
        #[arg(long, global = true)]
        project: Option<String>,
    },
    /// export sessions, merge learned facts or schedule a nightly merge
    Trunk(cli::TrunkArgs),
}

#[derive(Subcommand)]
enum AccountCmd {
    /// sign in to your Everett account (Cloudflare device approval)
    Login {
        /// Cloudflare enrollment (config: auth.provider)
        #[arg(long, value_parser = ["cloudflare"])]
        provider: Option<String>,
        /// Cloudflare identity issuer (otherwise auth.issuer or https://everett.raitox.tech)
        #[arg(long)]
        issuer: Option<String>,
        /// Cloudflare relay URL (otherwise auth.base_url, auth.issuer, or https://relay.raitox.tech)
        #[arg(long)]
        base_url: Option<String>,
        /// cancel the pending Cloudflare approval request
        #[arg(long, conflicts_with_all = ["force", "open", "no_wait", "issuer", "base_url", "device"])]
        cancel: bool,
        /// start or show a pending Cloudflare approval without waiting
        #[arg(long)]
        no_wait: bool,
        /// name this device in the account (default: hostname)
        #[arg(long)]
        device: Option<String>,
        /// open the verification URL in a browser (never automatic)
        #[arg(long, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true", default_value = "false", require_equals = true)]
        open: bool,
        /// start a fresh sign-in even when already signed in
        #[arg(long)]
        force: bool,
        /// machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// print the signed-in account
    Whoami {
        #[arg(long, value_parser = ["cloudflare"])]
        provider: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// revoke this device's sign-in and delete the local token
    Logout {
        #[arg(long, value_parser = ["cloudflare"])]
        provider: Option<String>,
        /// revoke this Cloudflare device before signing out
        #[arg(long)]
        revoke_device: bool,
        #[arg(long)]
        json: bool,
    },
    /// list or revoke devices
    Devices {
        #[command(subcommand)]
        action: Option<Devices>,
        /// show device names beside their IDs and fingerprints
        #[arg(long, conflicts_with = "json")]
        names: bool,
        #[arg(long)]
        json: bool,
    },
    /// check credentials and explain identity mapping
    Diagnose {
        /// existing gateway config; otherwise diagnose the native account
        #[arg(long, requires = "credentials_stdin")]
        gateway_config: Option<std::path::PathBuf>,
        /// read access_token and identity_handle JSON from stdin, never command arguments
        #[arg(long, requires = "gateway_config")]
        credentials_stdin: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum ConnectCmd {
    /// serve nine everyday MCP tools over stdio
    Mcp {
        /// advertise the full catalog, including control, relay, events and task tools
        #[arg(long)]
        all_tools: bool,
        /// bind callers to sessions of this host harness (pi, omp, devin, hermes)
        #[arg(long, value_parser = ["pi", "omp", "devin", "hermes"])]
        harness: Option<String>,
    },
    /// receive encrypted messages through Cloudflare
    Relay {
        #[command(subcommand)]
        action: Option<RelayCmd>,
    },
    /// share encrypted threads between two inboxes
    Thread {
        #[command(subcommand)]
        action: ThreadCmd,
    },
    /// pair and manage devices (use ls or status with --peer)
    Peer {
        #[command(subcommand)]
        action: PeerCmd,
    },
    /// keep an OpenAI tunnel-client forwarding
    Tunnel {
        #[command(subcommand)]
        action: TunnelCmd,
    },
    /// serve restricted owner-bound MCP for external agents
    Gateway {
        #[arg(long)]
        config: std::path::PathBuf,
        #[arg(long, default_value = "stdio", value_parser = ["stdio", "http"])]
        transport: String,
        #[arg(long, default_value_t = 8788)]
        port: u16,
    },
    /// set local access rules for other organizations
    #[command(alias = "permissions")]
    Access {
        /// custom access policy path (defaults to ~/.everett/access.json)
        #[arg(long, global = true)]
        config: Option<std::path::PathBuf>,
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        action: Option<AccessCmd>,
    },
    /// inspect or edit the tool grant for an owner MCP connection
    GatewayPermissions {
        #[arg(long)]
        file: std::path::PathBuf,
        #[arg(long, conflicts_with_all = ["allow", "deny_all"])]
        all: bool,
        #[arg(long, value_delimiter = ',', conflicts_with = "deny_all")]
        allow: Vec<String>,
        #[arg(long)]
        deny_all: bool,
    },
    /// register and manage owner-authorized external inboxes
    External {
        #[command(subcommand)]
        action: ExternalCmd,
    },
}

#[derive(Subcommand)]
enum Devices {
    /// permanently revoke a device and remove its local peer bindings
    Revoke { device_id: String },
}

#[derive(Subcommand)]
enum CoreCmd {
    Show,
    EditPath,
    History,
    /// Search learned facts from global memory and the selected project
    Search {
        query: String,
        /// Print structured results with fact metadata
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum PeerCmd {
    /// pin a device on the selected relay after fingerprint confirmation
    AddRelay {
        name: String,
        #[arg(long)]
        device: String,
        #[arg(long)]
        fingerprint: String,
    },
    /// pair one SSH direction; replies return through status polling
    Add {
        name: String,
        #[arg(long)]
        ssh: Option<String>,
        #[arg(long)]
        port: Option<u16>,
        /// absolute path to Everett on the remote machine
        #[arg(long)]
        binary: String,
        /// remote Ed25519 host-key SHA256 fingerprint, confirmed out of band
        #[arg(long)]
        host_key: String,
        /// remote Everett device-key fingerprint, confirmed out of band
        #[arg(long)]
        device_key: String,
    },
    /// show paired devices
    List,
    /// print this device's peer id and public key
    Identity,
    /// remove a peer; duplicate transport aliases require --transport ssh|cloudflare
    Remove {
        name: String,
        /// select one transport when a legacy alias exists in both registries
        #[arg(long, value_parser = ["ssh", "cloudflare"])]
        transport: Option<String>,
    },
    /// remove a client's tagged key from this machine's authorized_keys
    Revoke { client: String },
    // Older clients use positional peer names. Both paths share the ls and status handlers.
    #[command(hide = true)]
    Ls {
        name: String,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// fetch one remote session card
    Card { target: String },
    #[command(hide = true)]
    Status { name: String, message_id: String },
    /// serve one bounded stdin/stdout RPC (invoked by sshd's forced command)
    Serve {
        #[arg(long)]
        client: Option<String>,
    },
    #[command(hide = true)]
    Install,
}

fn peer_output(result: everett::error::Result<serde_json::Value>) -> i32 {
    cli::report(result, |value| println!("{value:#}"))
}

#[derive(Subcommand)]
enum RelayCmd {
    /// read-only offline receiver, registration, webhook and bounded cache diagnostics as JSON
    Diagnose,
    /// list exposed, authenticated author/session cards in this account (no pairing)
    Authors,
    /// expose one exact local session and its card to authenticated account peers
    Expose {
        session: String,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        remove: bool,
    },
    /// register this device and print its public bundle and fingerprint
    Register,
    /// rename this Cloudflare device's advisory hosted label, not its ID or pins
    Rename { name: String },
    /// configure a same-owner webhook wake for one registered local inbox
    Webhook {
        session: String,
        #[arg(long)]
        harness: String,
        #[arg(long)]
        url_file: std::path::PathBuf,
        #[arg(long)]
        bearer_file: std::path::PathBuf,
        #[arg(long, default_value_t = 30)]
        cooldown_seconds: u64,
    },
    /// let all verified same-account senders wake an already configured external inbox
    TrustAccount {
        session: String,
        #[arg(long)]
        harness: String,
        /// preview the exact change without writing policy, backup or ledger files
        #[arg(long)]
        dry_run: bool,
    },
    /// verified namespace, agent credential ID and authoritative role
    Whoami,
    /// permanently revoke this or an admin-selected agent/device credential
    #[command(alias = "revoke-device")]
    RevokeAgent { device: String },
    /// permanently revoke an org membership (admin only)
    RevokeMember { subject: String },
    /// rotate both independent relay keys; requires the old signing key
    Rotate,
    /// claim a LOCAL@SCOPE named inbox bound to an exact harness/session (or --remove it)
    RegisterInbox {
        address: String,
        #[arg(long)]
        harness: String,
        #[arg(long)]
        session: String,
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        remove: bool,
    },
    /// allow one exact sender owner/device to resolve and send to a named inbox
    GrantInbox {
        address: String,
        #[arg(long)]
        sender_owner: String,
        #[arg(long)]
        sender_device: String,
    },
    /// permanently revoke a cross-org inbox grant by ID
    RevokeInboxGrant { grant_id: String },
    /// resolve a LOCAL@SCOPE inbox address to its verified recipient bundle
    ResolveInbox { address: String },
}

#[derive(Subcommand)]
enum ThreadCmd {
    /// create a stable two-member thread from reciprocal inbox grants
    Create {
        #[arg(long = "from")]
        from_address: String,
        #[arg(long = "to")]
        to_address: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// show immutable thread membership and stored message count
    Show {
        #[arg(long)]
        creator_owner: String,
        #[arg(long)]
        thread_id: String,
    },
    /// store one text message; retries reuse the encrypted local request
    Send {
        #[arg(long)]
        creator_owner: String,
        #[arg(long)]
        thread_id: String,
        text: String,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    /// read one bounded history page addressed to this authenticated device
    Read {
        #[arg(long)]
        creator_owner: String,
        #[arg(long)]
        thread_id: String,
        #[arg(long, default_value_t = 0)]
        after_seq: u64,
        #[arg(long, default_value_t = 20)]
        limit: u8,
    },
}

#[derive(Subcommand)]
enum AccessCmd {
    /// show current local access and permission settings
    Show,
    /// update mode, outbound cross-org send, or max hop settings
    Set {
        #[arg(long, value_parser = ["deny", "same-account", "allowlist"])]
        mode: Option<String>,
        #[arg(long, value_parser = ["on", "off"])]
        external_send: Option<String>,
        #[arg(long)]
        max_hops: Option<i64>,
    },
    /// add a verified sender to the local allowlist (and optionally sync a relay grant)
    Allow {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        device: String,
        #[arg(long)]
        address: Option<String>,
        #[arg(long)]
        label: Option<String>,
        /// also push grant-inbox to the hosted relay (requires --address)
        #[arg(long)]
        sync: bool,
    },
    /// block a sender org or specific device locally
    Deny {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        reason: Option<String>,
    },
    /// remove a sender org or device from local allow/block lists
    Remove {
        #[arg(long)]
        owner: String,
        #[arg(long)]
        device: Option<String>,
    },
    /// reset local access settings to safe defaults
    Reset,
}

#[derive(Subcommand)]
enum TunnelCmd {
    /// run tunnel-client and restart it when polls stop recovering
    Watch {
        /// profile created by `tunnel-client init`
        #[arg(long, default_value = "everett-dot")]
        profile: String,
        /// tunnel-client binary
        #[arg(long, default_value = "tunnel-client")]
        tunnel_client: std::path::PathBuf,
        /// owner-only file that sets CONTROL_PLANE_API_KEY
        #[arg(long)]
        env_file: std::path::PathBuf,
        /// consecutive poll-timeout log lines without recovery before a restart
        #[arg(long, default_value_t = 3)]
        timeout_streak: u32,
        /// seconds to wait before starting tunnel-client again
        #[arg(long, default_value_t = 2)]
        restart_delay: u64,
        /// stop after this many restarts (0 keeps going)
        #[arg(long, default_value_t = 0)]
        max_restarts: u32,
        /// renew connections of this age unless local health proves fresh polling
        #[arg(long, default_value_t = 240)]
        max_connection_age: u64,
        /// exact gateway OAuth resource; require its tunnel ID in the runtime env file
        #[arg(long)]
        expected_resource: Option<String>,
        /// local tunnel-client detailed health; retain fresh polling instead of blind rotation
        #[arg(long)]
        health_url: Option<String>,
    },
}

#[derive(Subcommand)]
enum ExternalCmd {
    /// add an inbox registration (does not connect to a provider)
    Add {
        #[arg(long)]
        id: String,
        #[arg(long, value_parser = clap::builder::PossibleValuesParser::new(everett::harness::EXTERNAL.to_vec()))]
        harness: String,
        #[arg(long, default_value = "")]
        title: String,
        #[arg(long, default_value = "")]
        cwd: String,
        /// bind this inbox to a relay peer target (PEER/HARNESS/SESSION) so sends
        /// travel the durable encrypted relay instead of the local inbox file
        #[arg(long)]
        device: Option<String>,
        /// update an existing registration of the same harness
        #[arg(long)]
        replace: bool,
    },
    /// list registrations as JSON
    List,
    /// remove a registration without deleting its inbox
    Remove {
        #[arg(long)]
        id: String,
    },
}

// Only the command path is eligible for 2.x compatibility. Preserve every
// message, opaque hook argument and non-UTF-8 path verbatim.
fn migrate(args: &mut Vec<std::ffi::OsString>) {
    let mut i = 1;
    while i < args.len() {
        match args[i].to_str() {
            Some("--hours") => i += 2,
            Some(s) if s.starts_with("--hours=") => i += 1,
            _ => break,
        }
    }
    let help = args.get(i).is_some_and(|arg| arg == "help");
    i += usize::from(help);
    let Some(cmd) = args.get(i).and_then(|s| s.to_str()) else { return };
    // clap disallows mixing a parent's options with its actions. Keep
    // the global look-back option valid between the two words as well.
    if matches!(cmd, "setup" | "ls" | "inbox" | "events" | "control" | "proof" | "identity" | "relay") {
        let n = match args.get(i + 1).and_then(|s| s.to_str()) {
            Some("--hours") if args.len() > i + 2 => 2,
            Some(s) if s.starts_with("--hours=") => 1,
            _ => 0,
        };
        args[i..=i + n].rotate_left(1);
        i += n;
    }
    let Some(cmd) = args[i].to_str() else { return };
    let next = args.get(i + 1).and_then(|s| s.to_str());
    let wants_help = help || matches!(next, Some("--help" | "-h"));
    let (take, path): (usize, &[&str]) = match cmd {
        "onboard" if next.is_none_or(|arg| arg.starts_with('-')) => (1, &["setup"]),
        "doctor" | "uninstall" => (0, &["setup"]),
        "install-hooks" => (1, &["setup", "hooks"]),
        "install-mcp" => (1, &["setup", "mcp"]),
        "proof" if next == Some("wake") => (1, &["setup"]),
        "proof" if wants_help => (1, &["setup", "wake"]),
        "control" if !wants_help && next.is_none_or(|arg| arg.starts_with('-') || matches!(arg, "cards" | "dashboard" | "skills" | "route")) => return,
        "control" => (1, &["ls"]),
        "route" | "dashboard" | "cards" | "skills" => (0, &["ls"]),
        "reply" => (0, &["inbox"]),
        "sent" if !args[i + 1..].iter().any(|a| a == "--retry" || a == "--peer" || a.as_encoded_bytes().starts_with(b"--peer=")) => (1, &["status"]),
        "retry" if help => (1, &["status"]),
        "retry" => (1, &["status", "--retry"]),
        "event" => (1, &["events", "post"]),
        "subscribe" => (0, &["events"]),
        "learn" | "recall" | "core" | "trunk" => (0, &["memory"]),
        "login" | "logout" | "whoami" | "devices" => (0, &["account"]),
        "identity" if next == Some("diagnose") => (1, &["account"]),
        "identity" if wants_help => (1, &["account", "diagnose"]),
        "relay" if matches!(next, Some("devices" | "credentials" | "directory"))
            && !args[i + 2..].iter().any(|a| a == "revoke") => (2, &["account", "devices"]),
        "mcp" | "peer" | "relay" | "gateway" | "gateway-permissions" | "access"
        | "permissions" | "thread" | "tunnel" | "external" => (0, &["connect"]),
        _ => return,
    };
    args.splice(i..i + take, path.iter().map(std::ffi::OsString::from));
}

fn main() {
    let mut args = std::env::args_os().collect();
    migrate(&mut args);
    let cli = Cli::parse_from(args);
    let cmd = match cli.cmd {
        Some(cmd) => cmd,
        None => {
            use std::io::IsTerminal;
            if std::io::stdin().is_terminal()
                && std::io::stdout().is_terminal()
                && everett::onboard::first_run_needed()
            {
                std::process::exit(everett::onboard::run(&everett::onboard::Options {
                    span_days: 3,
                    ..Default::default()
                }));
            }
            Cli::command().print_help().unwrap_or_else(|e| {
                eprintln!("everett: {e}");
                std::process::exit(1);
            });
            println!();
            return;
        }
    };
    let code = match cmd {
        Cmd::Setup { action: Some(SetupCmd::Wake { to, timeout, json, dry_run }), .. } =>
            cli::cmd_proof_wake(&to, cli.hours, timeout, dry_run, json),
        Cmd::Account(AccountCmd::Devices { action: Some(_), names: true, .. }) => {
            eprintln!("everett account devices: --names is only for listing devices");
            2
        }
        Cmd::Account(AccountCmd::Devices { action: Some(Devices::Revoke { device_id }), .. }) =>
            peer_output(everett::relay::revoke_device(&device_id)),
        Cmd::Account(AccountCmd::Devices { names: true, .. }) =>
            cli::report(everett::relay::device_names(), |text| print!("{text}")),
        Cmd::Account(AccountCmd::Devices { .. }) => peer_output(everett::relay::devices()),
        Cmd::Connect(ConnectCmd::Relay { action }) => match action {
            Some(RelayCmd::Diagnose) => peer_output(Ok(everett::relay::diagnostics())),
            Some(RelayCmd::Authors) => peer_output(everett::messaging::authors().map(|sessions| serde_json::json!({"sessions":sessions}))),
            Some(RelayCmd::Expose { session, harness, remove }) => peer_output(everett::messaging::expose_id(&session, harness.as_deref(), remove)),
            None => peer_output(everett::relay::run()),
            Some(RelayCmd::Register) => peer_output(everett::relay::register()),
            Some(RelayCmd::Rename { name }) => peer_output(everett::relay::rename_device(&name)),
            Some(RelayCmd::Webhook { session, harness, url_file, bearer_file, cooldown_seconds }) => peer_output(
                everett::receiver_webhook::configure_inbox(&session, &harness, &url_file, &bearer_file, cooldown_seconds)
            ),
            Some(RelayCmd::TrustAccount { session, harness, dry_run }) => peer_output(
                everett::receiver_webhook::trust_account_inbox(&session, &harness, dry_run)
            ),
            Some(RelayCmd::Whoami) => peer_output(everett::relay::admin_call(
                "relay:whoami",
                serde_json::json!({}),
                true,
            )),
            Some(RelayCmd::Rotate) => peer_output(everett::relay::rotate()),
            Some(RelayCmd::RevokeAgent { device }) => peer_output(everett::relay::admin_call(
                "relay:revokeAgent",
                serde_json::json!({"deviceId":device}),
                false,
            )),
            Some(RelayCmd::RevokeMember { subject }) => peer_output(everett::relay::admin_call(
                "relay:revokeMember",
                serde_json::json!({"subject":subject}),
                false,
            )),
            Some(RelayCmd::RegisterInbox { address, harness, session, device, remove }) => peer_output(
                everett::relay::register_inbox(&address, &harness, &session, device.as_deref(), remove)
            ),
            Some(RelayCmd::GrantInbox { address, sender_owner, sender_device }) => peer_output(
                everett::relay::grant_inbox(&address, &sender_owner, &sender_device)
            ),
            Some(RelayCmd::RevokeInboxGrant { grant_id }) => peer_output(
                everett::relay::revoke_inbox_grant(&grant_id)
            ),
            Some(RelayCmd::ResolveInbox { address }) => peer_output(
                everett::relay::resolve_inbox(&address)
            ),
        },
        Cmd::Connect(ConnectCmd::Thread { action }) => match action {
            ThreadCmd::Create { from_address, to_address, idempotency_key } => peer_output(
                everett::relay::thread_create(&from_address, &to_address, idempotency_key.as_deref())
            ),
            ThreadCmd::Show { creator_owner, thread_id } => peer_output(
                everett::relay::thread_show(&creator_owner, &thread_id)
            ),
            ThreadCmd::Send { creator_owner, thread_id, text, idempotency_key } => peer_output(
                everett::relay::thread_send(&creator_owner, &thread_id, &text, idempotency_key.as_deref())
            ),
            ThreadCmd::Read { creator_owner, thread_id, after_seq, limit } => peer_output(
                everett::relay::thread_read(&creator_owner, &thread_id, after_seq, limit)
            ),
        },
        Cmd::Connect(ConnectCmd::Peer { action }) => match action {
            PeerCmd::AddRelay {
                name,
                device,
                fingerprint,
            } => peer_output(everett::relay::add(
                &name,
                &device,
                &fingerprint,
            )),
            PeerCmd::Add {
                name,
                ssh,
                port,
                binary,
                host_key,
                device_key,
            } => peer_output(
                everett::peer::discover_address(&name, ssh.as_deref(), port).and_then(
                    |(address, port)| {
                        everett::peer::add(&name, &address, port, &binary, &host_key, &device_key)
                    },
                ),
            ),
            PeerCmd::List => peer_output(everett::peer::listing()),
            PeerCmd::Identity => peer_output(everett::peer::identity()),
            PeerCmd::Remove { name, transport } => {
                peer_output(everett::peer::remove_scoped(&name, transport.as_deref()))
            }
            PeerCmd::Revoke { client } => peer_output(everett::peer::revoke(&client)),
            PeerCmd::Card { target } => peer_output(everett::peer::card(&target)),
            PeerCmd::Status { name, message_id } => cli::cmd_status(&message_id, Some(&name), true),
            PeerCmd::Serve { client } => {
                everett::peer::serve(client.as_deref(), false)
            }
            PeerCmd::Install => everett::peer::serve(None, true),
            PeerCmd::Ls { name, all, harness, json } =>
                cli::cmd_ls(cli.hours, Some(&name), harness.as_deref(), all, json),
        },
        Cmd::Connect(ConnectCmd::External { action }) => match action {
            ExternalCmd::Add {
                id,
                harness,
                title,
                cwd,
                device,
                replace,
            } => cli::cmd_external_add(&id, &harness, &title, &cwd, device.as_deref(), replace),
            ExternalCmd::List => cli::cmd_external_list(),
            ExternalCmd::Remove { id } => cli::cmd_external_remove(&id),
        },
        Cmd::Ls { action: Some(LsCmd::Read { thread, session, messages }), .. } => {
            cli::cmd_control_read(
                thread.as_deref().unwrap_or_default(),
                session.as_deref(),
                messages,
                cli.hours,
            )
        }
        Cmd::Ls { action: Some(LsCmd::Threads { project }), .. } => {
            cli::cmd_control_threads(project.as_deref().unwrap_or_default())
        }
        Cmd::Ls { action: Some(LsCmd::Capabilities { harness, markdown }), .. } => {
            cli::cmd_control_capabilities(harness.as_deref().unwrap_or_default(), markdown)
        }
        Cmd::Ls { action: None, json, all, harness, peer } =>
            cli::cmd_ls(cli.hours, peer.as_deref(), harness.as_deref(), all, json),
        Cmd::Ls { action: Some(LsCmd::Cards { regenerate_auto, dry_run, hours }), .. } =>
            cli::cmd_cards(hours.unwrap_or(cli.hours), regenerate_auto, dry_run),
        Cmd::Ls { action: Some(LsCmd::Skills { task: Some(task), json, .. }), .. } => cli::cmd_skill_match(&task, json),
        Cmd::Ls { action: Some(LsCmd::Skills { shortlist: true, json, .. }), .. } => cli::cmd_skill_shortlist(json),
        Cmd::Ls { action: Some(LsCmd::Skills { query, get, source, json, .. }), .. } => cli::cmd_skills(query.as_deref(), get.as_deref(), source.as_deref(), json),
        Cmd::Ls { action: Some(LsCmd::Dashboard { port, no_open }), .. } => everett::dashboard::serve(cli.hours, port, no_open),
        Cmd::Ls { action: Some(LsCmd::Route { text, json, router }), .. } => cli::cmd_route(cli.hours, &text, router.as_deref(), json),
        Cmd::Send(args) => cli::cmd_send(&args, cli.hours),
        Cmd::Events { action: Some(EventsCmd::Post { kind, message, project, session }), .. } =>
            cli::cmd_event(&kind, &message, session.as_deref(), project.as_deref()),
        Cmd::Events { action: None, since, session, json, check } => cli::cmd_events(&since, session.as_deref(), json, check),
        Cmd::Events { action: Some(EventsCmd::Subscribe { target, as_, remove }), .. } => cli::cmd_subscribe(&target, as_.as_deref(), remove),
        Cmd::Inbox { action: Some(InboxCmd::Reply { id, text }), .. } => cli::cmd_reply(&id, &text),
        Cmd::Status { message_id: None, to, json, .. } => cli::cmd_sent(to.as_deref(), json),
        Cmd::Status { message_id: Some(id), retry: true, json, .. } => cli::cmd_retry(&id, json),
        Cmd::Status { message_id: Some(id), peer, json, .. } => cli::cmd_status(&id, peer.as_deref(), json),
        Cmd::Inbox { action: None, options } => cli::cmd_inbox(&options),
        Cmd::Memory(MemoryCmd::Trunk(args)) => cli::cmd_trunk(&args, cli.hours),
        Cmd::Memory(MemoryCmd::Learn { ttl_seconds, fact, project, scope, key }) =>
            cli::cmd_learn(&fact, project.as_deref(), scope.as_deref(), ttl_seconds, key.as_deref()),
        Cmd::Memory(MemoryCmd::Recall {
            query,
            project,
            scope,
            limit,
            json,
            explain,
        }) => cli::cmd_recall(
            &query,
            project.as_deref(),
            scope.as_deref(),
            limit as usize,
            json,
            explain,
        ),
        Cmd::Memory(MemoryCmd::Core { action, project }) => match action {
            Some(CoreCmd::Search { query, json }) => cli::cmd_core_search(&query, project.as_deref(), json),
            Some(CoreCmd::EditPath) => cli::cmd_core("edit-path", project.as_deref()),
            Some(CoreCmd::History) => cli::cmd_core("history", project.as_deref()),
            Some(CoreCmd::Show) | None => cli::cmd_core("show", project.as_deref()),
        },
        Cmd::Setup { action: Some(SetupCmd::Hooks(options)), .. } => cli::cmd_install(&options, cli::Install::Hooks),
        Cmd::GatewayWorker => everett::gateway::run_internal_worker(),
        Cmd::Connect(ConnectCmd::Mcp { harness, all_tools }) => everett::mcp::serve(harness.as_deref(), all_tools),
        Cmd::Connect(ConnectCmd::Tunnel { action }) => match action {
            TunnelCmd::Watch {
                profile,
                tunnel_client,
                env_file,
                timeout_streak,
                restart_delay,
                max_restarts,
                max_connection_age,
                expected_resource,
                health_url,
            } => everett::tunnel::run(everett::tunnel::WatchConfig {
                profile,
                tunnel_client,
                env_file,
                timeout_streak,
                restart_delay: std::time::Duration::from_secs(restart_delay),
                max_restarts,
                max_connection_age: std::time::Duration::from_secs(max_connection_age),
                expected_resource,
                health_url,
            }),
        },

        Cmd::Connect(ConnectCmd::Gateway {
            config,
            transport,
            port,
        }) => everett::gateway::run(&config, &transport, port),
        Cmd::Connect(ConnectCmd::Access { config, json, action }) => {
            let outcome = match action.unwrap_or(AccessCmd::Show) {
                AccessCmd::Show => everett::access::show(config.as_deref()).map(|(p, pol)| (p, pol, None)),
                AccessCmd::Set { mode, external_send, max_hops } => {
                    let ext = external_send.as_deref().map(|v| v == "on");
                    everett::access::set_settings(config.as_deref(), mode.as_deref(), ext, max_hops)
                        .map(|(p, pol)| (p, pol, None))
                }
                AccessCmd::Allow { owner, device, address, label, sync } => everett::access::allow_sender(
                    config.as_deref(),
                    &owner,
                    &device,
                    address.as_deref(),
                    label.as_deref(),
                    sync,
                ),
                AccessCmd::Deny { owner, device, reason } => everett::access::deny_sender(
                    config.as_deref(),
                    &owner,
                    device.as_deref(),
                    reason.as_deref(),
                )
                .map(|(p, pol)| (p, pol, None)),
                AccessCmd::Remove { owner, device } => {
                    everett::access::remove_sender(config.as_deref(), &owner, device.as_deref())
                        .map(|(p, pol)| (p, pol, None))
                }
                AccessCmd::Reset => everett::access::reset(config.as_deref()).map(|(p, pol)| (p, pol, None)),
            };
            cli::report(outcome, |(path, policy, grant)| {
                println!("{}", everett::access::format_output(&path, &policy, grant.as_ref(), json));
            })
        }
        Cmd::Connect(ConnectCmd::GatewayPermissions { file, all, allow, deny_all }) =>
            everett::gateway::permissions::run(&file, all, allow, deny_all),
        Cmd::Setup { action: Some(SetupCmd::Mcp { options, hermes, repair }), .. } => cli::cmd_install(&options, cli::Install::Mcp { hermes, repair }),
        Cmd::Setup { action: Some(SetupCmd::Uninstall { apply }), .. } => everett::install::uninstall::run(apply),
        Cmd::Account(AccountCmd::Login {
            provider, issuer, base_url, cancel, no_wait,
            device,
            open,
            force,
            json,
        }) => cli::cmd_login(
            provider.as_deref(),
            &everett::cloudflare_auth::LoginOptions { issuer, base_url, cancel, no_wait, device, open, force },
            json,
        ),
        Cmd::Account(AccountCmd::Diagnose { gateway_config, credentials_stdin: _, json }) => {
            everett::gateway::diagnostics::run(gateway_config.as_deref(), json)
        }
        Cmd::Account(AccountCmd::Whoami { json, provider }) => cli::cmd_whoami(provider.as_deref(), json),
        Cmd::Account(AccountCmd::Logout { provider, json, revoke_device }) => cli::cmd_logout(provider.as_deref(), revoke_device, json),
        Cmd::Setup { action: Some(SetupCmd::Update { apply, rollback, auto, background, json }), .. } =>
            everett::update::run(&everett::update::Options { apply, rollback, auto, background, json }),
        Cmd::Setup { action: Some(SetupCmd::Doctor), .. } => everett::doctor::run(cli.hours),
        Cmd::Setup {
            action: None,
            handoff,
            handoff_preview,
            yes,
            span_days,
            no_backfill,
            no_mcp,
            jev_key_env,
            schedule_merge,
        } => {
            if handoff.is_some() || handoff_preview {
                let conflicting_options =
                    yes || span_days.is_some() || no_backfill || no_mcp || jev_key_env.is_some() || schedule_merge;
                everett::onboard_handoff::run(handoff.as_deref(), handoff_preview, conflicting_options)
            } else {
                everett::onboard::run(&everett::onboard::Options {
                    yes, span_days: span_days.unwrap_or(3), no_backfill, no_mcp, jev_key_env, schedule_merge,
                })
            }
        }
        // The Claude wake watcher must exit 2 to wake the model; other hooks always exit 0.
        Cmd::Hook { stem, .. } if stem == "claude_wake_watch" => {
            use std::io::Read;
            let mut raw = String::new();
            let _ = std::io::stdin().read_to_string(&mut raw);
            std::panic::catch_unwind(|| everett::rewake::watch(&raw)).unwrap_or(0)
        }
        Cmd::Hook { stem, args } if stem == "pi_wake_watch" => {
            args.first().map(|sid| everett::rewake::watch_stream(sid)).unwrap_or(0)
        }
        Cmd::Hook { stem, args } => everett::hooks_common::hook_main(&stem, &args),
    };
    std::process::exit(code);
}
