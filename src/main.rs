use clap::Parser;
use estado::cli::{Cli, Cmd};
use estado::install::{self, Target};
use estado::store::{CmdError, Store};
use estado::tui::project::Start;
use estado::{clock, commands, git, handoff, hook, import, project, registry, status, tui};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Normal output to stdout; a closed pipe (`estado status | head -1`) is not an error.
macro_rules! say {
    ($($t:tt)*) => {{
        use std::io::Write;
        let _ = writeln!(std::io::stdout(), $($t)*);
    }};
}

macro_rules! sayn {
    ($($t:tt)*) => {{
        use std::io::Write;
        let _ = write!(std::io::stdout(), $($t)*);
    }};
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("estado: {e}");
            ExitCode::from(e.exit_code() as u8)
        }
    }
}

fn run(cli: &Cli) -> Result<(), CmdError> {
    if let Some(Cmd::Hook { agent, event }) = &cli.cmd {
        run_hook(agent, event);
        return Ok(());
    }
    let cwd = std::env::current_dir()
        .map_err(|e| CmdError::Io(format!("cannot read current folder: {e}")))?;
    let cmd = match &cli.cmd {
        Some(Cmd::Init { path, detail }) => {
            let target = path.clone().or_else(|| cli.project.clone()).unwrap_or(cwd);
            return init(&target, *detail);
        }
        Some(Cmd::All { server }) => {
            return all(cli.recent, server.as_deref().or(cli.server.as_deref()));
        }
        Some(Cmd::Install(a)) => return install_cmd(*a, true),
        Some(Cmd::Uninstall(a)) => return install_cmd(*a, false),
        Some(Cmd::Serve(a)) => return serve_cmd(a),
        Some(Cmd::Connect {
            url,
            name,
            list,
            remove,
        }) => return connect_cmd(url.as_deref(), name.as_deref(), *list, remove.as_deref()),
        None => return viewer(cli, &cwd),
        Some(c) => c,
    };
    let home = registry::home();
    let start = cli.project.clone().unwrap_or_else(|| cwd.clone());
    let root = project::find_root(&start, home.as_deref()).ok_or_else(|| {
        CmdError::Usage("no estado project here — run `estado init` first".into())
    })?;
    if let Cmd::Status { full } = cmd {
        return print_status(&root, *full, home);
    }
    if let Cmd::Handoff { id } = cmd {
        let board = Store::new(root.clone()).board()?;
        if let Some(id) = id
            && !handoff::exists(&board, *id)
        {
            return Err(CmdError::Usage(format!("no such task: {id}")));
        }
        let now = clock::now().timestamp();
        sayn!(
            "{}",
            handoff::render(&board, &board.display_name(&root), *id, now)
        );
        return Ok(());
    }
    if let Cmd::Import { file, note } = cmd {
        // A missing or unreadable input file is bad input, not a write failure.
        let text = std::fs::read_to_string(file)
            .map_err(|e| CmdError::Usage(format!("cannot read {}: {e}", file.display())))?;
        let note = note.as_deref().unwrap_or(import::DEFAULT_NOTE);
        let out = import::import(&Store::new(root), &text, note, &clock::now())?;
        say!("{}", out.stdout);
        if let Some(w) = out.warning {
            eprintln!("warning: {w}");
        }
        return Ok(());
    }
    let env_actor = std::env::var("ESTADO_AGENT")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let actor_owned = cli.actor.clone().or(env_actor);
    let actor = actor_owned.as_deref();
    if let Cmd::Agents = cmd {
        let store = Store::new(root);
        let board = store.board()?;
        if board.agents.is_empty() {
            say!("AGENTS none");
            return Ok(());
        }
        let plan = board.current();
        let mut list: Vec<&estado::replay::AgentInfo> = board.agents.values().collect();
        list.sort_by_key(|a| {
            (
                !a.active,
                board.master.as_deref() != Some(a.handle.as_str()),
                a.handle.as_str(),
            )
        });
        for a in list {
            let role = if board.master.as_deref() == Some(a.handle.as_str()) {
                "master"
            } else if a.active {
                "worker"
            } else {
                "left"
            };
            let claims: Vec<String> = plan
                .visible_tasks()
                .into_iter()
                .filter(|t| t.owner.as_deref() == Some(a.handle.as_str()))
                .map(|t| t.id.to_string())
                .collect();
            let locks: Vec<&str> = board
                .locks
                .values()
                .filter(|l| l.owner == a.handle)
                .map(|l| l.resource.as_str())
                .collect();
            let pending = board.pending_messages_for(&a.handle).len();
            let mut line = format!(
                "@{} [{}] ({}, {}, {})",
                a.handle,
                role,
                a.tool,
                a.color,
                a.mode.word()
            );
            if !claims.is_empty() {
                line.push_str(&format!(" claims:{}", claims.join(",")));
            }
            if !locks.is_empty() {
                line.push_str(&format!(" locks:{}", locks.join(",")));
            }
            if pending > 0 {
                line.push_str(&format!(" inbox:{pending}"));
            }
            say!("{line}");
        }
        return Ok(());
    }
    if let Cmd::Inbox { agent } = cmd {
        let store = Store::new(root);
        let board = store.board()?;
        let explicit = agent.as_deref().or(actor);
        let handle = if board.is_multi_agent() {
            Some(commands::require_actor(&board, explicit)?)
        } else {
            commands::resolve_actor(&board, explicit)?
        };
        let delivered = estado::recall::deliver_for(&store, handle.as_deref(), &clock::now())?;
        let post_board = store.board()?;
        let offers: Vec<String> = match handle.as_deref() {
            Some(me) => post_board
                .current()
                .visible_tasks()
                .into_iter()
                .filter_map(|t| {
                    let o = t.offered_to.as_ref()?;
                    (o.to == me).then(|| {
                        let note = o
                            .note
                            .as_deref()
                            .map(|n| format!(" — {n}"))
                            .unwrap_or_default();
                        format!(
                            "OFFER task {} (\"{}\") from @{}{note} (accept with `estado accept {}`)",
                            t.id, t.title, o.from, t.id
                        )
                    })
                })
                .collect(),
            None => Vec::new(),
        };
        if delivered.is_empty() && offers.is_empty() {
            say!("INBOX EMPTY");
        } else {
            for l in delivered {
                say!("{l}");
            }
            for o in offers {
                say!("{o}");
            }
        }
        return Ok(());
    }
    if let Cmd::Wait { agent, timeout } = cmd {
        let shown_root = root.clone();
        let store = Store::new(root);
        let b = store.board()?;
        let explicit = agent.as_deref().or(actor);
        let resolved_agent = match explicit {
            Some(raw) => {
                if b.agents.is_empty() {
                    let clean = estado::agents::strip_at(raw.trim()).to_ascii_lowercase();
                    if !estado::agents::is_valid_handle(&clean) {
                        return Err(CmdError::Usage(format!("invalid agent handle {raw:?}")));
                    }
                    Some(clean)
                } else {
                    let info = b.resolve_agent(raw).map_err(CmdError::Usage)?;
                    Some(info.handle.clone())
                }
            }
            None if b.is_multi_agent() => Some(commands::require_actor(&b, None)?),
            None => None,
        };
        let timeout_dur = timeout.map(std::time::Duration::from_secs);
        use estado::recall::Waited;
        match estado::recall::wait_for(
            &store,
            resolved_agent.as_deref(),
            std::time::Duration::from_secs(1),
            timeout_dur,
        )? {
            Waited::Delivered(lines) => {
                for l in lines {
                    say!("{l}");
                }
                if timeout_dur.is_none() {
                    say!(
                        "{}",
                        estado::recall::restart_line_for(&shown_root, resolved_agent.as_deref())
                    );
                }
            }
            Waited::AlreadyRunning => say!("{}", estado::recall::ALREADY_RUNNING),
            Waited::Updated => say!(
                "{}",
                estado::recall::updated_line_for(&shown_root, resolved_agent.as_deref())
            ),
            Waited::TimedOut => say!("TIMEOUT"),
            Waited::Orphaned => {}
        }
        return Ok(());
    }
    let out = commands::run_write_as(&Store::new(root), cmd, &cwd, actor)?;
    say!("{}", out.stdout);
    if let Some(w) = out.warning {
        eprintln!("warning: {w}");
    }
    Ok(())
}

fn print_status(root: &Path, full: bool, home: Option<PathBuf>) -> Result<(), CmdError> {
    let opts = status::StatusOpts {
        full,
        now: clock::now().timestamp(),
        home,
        git_repo: git::is_repo(root),
    };
    let board = Store::new(root.to_path_buf()).board()?;
    sayn!(
        "{}",
        status::render(&board, &board.display_name(root), &opts)
    );
    Ok(())
}

/// No verb: the viewer on a terminal, `estado status` otherwise.
fn viewer(cli: &Cli, cwd: &Path) -> Result<(), CmdError> {
    let home = registry::home();
    if let Some(srv) = cli.server.as_deref() {
        let h = home.ok_or_else(|| CmdError::Usage("HOME is not set".into()))?;
        let (_client, v) = tui::remote::connect_server(&h, srv).map_err(CmdError::Usage)?;
        if !std::io::stdout().is_terminal() {
            sayn!("{}", tui::remote::render_server_status(srv, &v));
            return Ok(());
        }
        return tui::project::run(Start::Server(srv.to_string()), cli.recent)
            .map_err(|e| CmdError::Io(format!("viewer: {e}")));
    }
    let start = cli.project.clone().unwrap_or_else(|| cwd.to_path_buf());
    let root = project::find_root(&start, home.as_deref());
    if !std::io::stdout().is_terminal() {
        let root = root.ok_or_else(|| {
            CmdError::Usage("no estado project here — run `estado init` first".into())
        })?;
        return print_status(&root, false, home);
    }
    let start = match root {
        Some(r) => Start::Project(r),
        None => Start::All,
    };
    tui::project::run(start, cli.recent).map_err(|e| CmdError::Io(format!("viewer: {e}")))
}

/// `estado all`: the all projects screen. Needs a terminal.
fn all(recent: usize, server: Option<&str>) -> Result<(), CmdError> {
    if !std::io::stdout().is_terminal() {
        if let Some(srv) = server {
            let h = registry::home().ok_or_else(|| CmdError::Usage("HOME is not set".into()))?;
            let (_client, v) = tui::remote::connect_server(&h, srv).map_err(CmdError::Usage)?;
            sayn!("{}", tui::remote::render_server_status(srv, &v));
            return Ok(());
        }
        return Err(CmdError::Usage(
            "estado all needs a terminal (try `estado status` inside a project)".into(),
        ));
    }
    let start = match server {
        Some(srv) => Start::Server(srv.to_string()),
        None => Start::All,
    };
    tui::project::run(start, recent).map_err(|e| CmdError::Io(format!("viewer: {e}")))
}

/// `estado connect`: save, list, or remove remote server connections in `~/.estado/servers`.
fn connect_cmd(
    url: Option<&str>,
    name: Option<&str>,
    list: bool,
    remove: Option<&str>,
) -> Result<(), CmdError> {
    use estado::server::client::Client;
    use estado::server::client::servers::{
        SavedServer, check_server_name, load_servers, parse_pair_url, remove_server, save_server,
    };

    let home = registry::home().ok_or_else(|| CmdError::Usage("HOME is not set".into()))?;
    if list {
        let saved = load_servers(&home);
        if saved.is_empty() {
            say!("no saved remote servers (add one with `estado connect <PAIR_URL>`)");
        } else {
            let w = saved.iter().map(|s| s.name.len()).max().unwrap_or(0);
            for s in saved {
                say!("{:w$}  {}", s.name, s.addrs.join(", "));
            }
        }
        return Ok(());
    }
    if let Some(target) = remove {
        let removed = remove_server(&home, target).map_err(CmdError::Io)?;
        if !removed {
            return Err(CmdError::Usage(format!("no saved server named {target:?}")));
        }
        say!("{target} REMOVED");
        return Ok(());
    }
    let Some(raw_url) = url else {
        return Err(CmdError::Usage(
            "pass a pair URL (`estado connect estado://pair?...`), `--list`, or `--remove NAME`"
                .into(),
        ));
    };
    let parsed = parse_pair_url(raw_url).map_err(CmdError::Usage)?;
    let raw_name = name
        .filter(|s| !s.trim().is_empty())
        .map(String::from)
        .or(parsed.name)
        .unwrap_or_else(|| "remote".to_string());
    let server_name = check_server_name(&raw_name).map_err(CmdError::Usage)?;
    let (client, v) = Client::connect_any(&parsed.addrs, &parsed.fingerprint, &parsed.token)
        .map_err(CmdError::Io)?;
    let count = v["projects"].as_array().map_or(0, Vec::len);
    save_server(
        &home,
        SavedServer {
            name: server_name.clone(),
            addrs: parsed.addrs,
            fingerprint: parsed.fingerprint,
            token: parsed.token,
        },
    )
    .map_err(CmdError::Io)?;
    say!(
        "connected to {server_name} ({}, {count} project{})",
        client.addr,
        if count == 1 { "" } else { "s" }
    );
    Ok(())
}

fn init(target: &Path, detail: bool) -> Result<(), CmdError> {
    let home = registry::home();
    if let Some(h) = &home
        && let (Ok(a), Ok(b)) = (std::fs::canonicalize(target), std::fs::canonicalize(h))
        && a == b
    {
        return Err(CmdError::Usage(
            "refusing to init in your home folder (~/.estado is estado's global state)".into(),
        ));
    }
    let root: PathBuf = project::init(target).map_err(|e| {
        CmdError::Io(format!(
            "cannot create {}/{}: {e}",
            target.display(),
            project::DIR
        ))
    })?;
    if detail {
        // Only a new log starts in detail mode; an existing one uses `estado detail on`.
        let store = Store::new(root.clone());
        let written = store.transact_opt_at(&clock::now(), |b| {
            if b.detail {
                return Ok(None);
            }
            if b.last_at.is_some() {
                return Err(CmdError::Usage(
                    "this project already has a log; use `estado detail on`".into(),
                ));
            }
            Ok(Some(estado::event::Event::DetailOn { reason: None }))
        });
        written?;
    }
    say!("estado: initialized {}", root.display());
    let reg = match &home {
        Some(h) => registry::add(h, &root)
            .map(|_| ())
            .map_err(|e| e.to_string()),
        None => Err("HOME is not set".into()),
    };
    if let Err(e) = reg {
        eprintln!("warning: could not register project: {e}");
    }
    Ok(())
}

/// Never fails: unknown names, bad input, panics and I/O errors all end silently.
fn run_hook(agent: &str, event: &str) {
    use std::io::{Read, Write};
    let (Ok(agent), Ok(event)) = (
        agent.parse::<hook::Agent>(),
        event.parse::<hook::HookEvent>(),
    ) else {
        return;
    };
    let mut raw = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut raw);
    let stdin = String::from_utf8_lossy(&raw).into_owned();
    let out = std::panic::catch_unwind(|| {
        let cwd = std::env::current_dir().unwrap_or_default();
        let input = hook::parse_input(&stdin, &cwd);
        hook::run(
            agent,
            event,
            &input,
            registry::home().as_deref(),
            &clock::now(),
        )
    });
    if let Ok(Some(text)) = out {
        let mut so = std::io::stdout();
        let _ = so.write_all(text.as_bytes());
        let _ = so.flush();
    }
}

/// `estado install` / `uninstall`.
fn install_cmd(a: estado::cli::InstallArgs, installing: bool) -> Result<(), CmdError> {
    let home = registry::home().ok_or_else(|| CmdError::Usage("HOME is not set".into()))?;
    let mut targets = Vec::new();
    if a.claude {
        targets.push(Target::Claude);
    }
    if a.codex {
        targets.push(Target::Codex);
    }
    if a.antigravity {
        targets.push(Target::Antigravity);
    }
    if a.server {
        targets.push(Target::Server);
    }
    let named = !targets.is_empty();
    if !named {
        targets = install::detect(&home);
    }
    // A plain uninstall also removes the server service, when it was set up.
    if !named && !installing && install::server::unit_path(&home).exists() {
        targets.push(Target::Server);
    }
    if targets.is_empty() {
        return Err(CmdError::Usage(
            "no agents found (~/.claude, ~/.codex, ~/.gemini); name one with --claude".into(),
        ));
    }
    let exe = std::env::current_exe()
        .map_err(|e| CmdError::Io(format!("cannot find the estado binary: {e}")))?;
    let stamp = clock::now().strftime("%Y%m%d-%H%M%S").to_string();
    let mut failed = false;
    for t in targets {
        let ops = if installing {
            install::install_ops(t, &home, &exe)
        } else {
            install::uninstall_ops(t, &home)
        };
        say!("{}:", t.name());
        if t == Target::Server && !a.dry_run {
            if installing {
                // The service's log goes to ~/.estado/serve.log.
                let d = home.join(".estado");
                std::fs::create_dir_all(&d)
                    .map_err(|e| CmdError::Io(format!("cannot create {}: {e}", d.display())))?;
            } else if install::server::unit_path(&home).exists() {
                match install::server::run_cmds(&install::server::remove_cmds()) {
                    Ok(()) => say!("stopped the server"),
                    Err(e) => say!("the server was not running ({e})"),
                }
            }
        }
        let report = install::apply(&ops, &home, &stamp, a.dry_run)?;
        for m in &report.messages {
            say!("{m}");
        }
        for e in &report.errors {
            eprintln!("estado: {e}");
        }
        if !report.failed && !a.dry_run {
            for n in install::notes(t, installing, &home) {
                say!("{n}");
            }
        }
        failed |= report.failed;
    }
    if failed {
        return Err(CmdError::Io("some targets were skipped".into()));
    }
    Ok(())
}

/// `estado serve` and its pair, clients and revoke.
fn serve_cmd(a: &estado::cli::ServeArgs) -> Result<(), CmdError> {
    use estado::cli::ServeCmd;
    use estado::server;
    let home = registry::home().ok_or_else(|| CmdError::Usage("HOME is not set".into()))?;
    match &a.action {
        Some(ServeCmd::Pair { name, addr }) => {
            let now = clock::stamp(&clock::now());
            sayn!("{}", server::pair_cmd(&home, name, addr, &now)?);
            Ok(())
        }
        Some(cmd @ (ServeCmd::Start | ServeCmd::Stop)) => {
            use estado::install::server as service;
            let unit = service::unit_path(&home);
            if !unit.exists() {
                return Err(CmdError::Usage(format!(
                    "no server service ({} is missing): run `estado install --server` first",
                    unit.display()
                )));
            }
            if matches!(cmd, ServeCmd::Start) {
                service::run_cmds(&service::start_cmds(&home))?;
                say!("estado serve: started (it also starts at every login)");
            } else {
                service::run_cmds(&service::stop_cmds())?;
                say!("estado serve: stopped (it starts again at the next login)");
            }
            Ok(())
        }
        Some(ServeCmd::Clients) => {
            sayn!("{}", server::clients_cmd(&home));
            Ok(())
        }
        Some(ServeCmd::Revoke { name }) => {
            if !server::creds::revoke(&home, name)? {
                return Err(CmdError::Usage(format!("no paired device named {name:?}")));
            }
            say!("{name} REVOKED");
            Ok(())
        }
        None => server::run::serve(&home, &a.listen, a.stop_on_eof),
    }
}
