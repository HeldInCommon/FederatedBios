//! `hic-commons`: start a node or a commons.
//!
//! Reads settings from the environment (see `readme.md`), decides the role
//! for the data folder, then serves until Ctrl-C or SIGTERM. All behaviour
//! lives in the library (`src/lib.rs`).

use std::net::SocketAddr;
use std::sync::Arc;

use hic_commons::{app, config::Config, now, role, store::Store, vouching};

/// Start the server. Any start-up failure is printed as one plain line and
/// the process exits with code 2, rather than a panic and a stack trace.
///
/// Learner note: `#[tokio::main]` turns this `async fn` into an ordinary
/// `main` that starts the Tokio runtime and runs it to the end.
#[tokio::main]
async fn main() {
    let config = Config::from_env();
    if let Err(e) = run(config).await {
        eprintln!("hic-commons: {e}");
        std::process::exit(2);
    }
}

/// Open the data folder, settle its role (node or commons), print the
/// one-time links for the operator, and serve until stopped.
///
/// **Writes**, only the first time each is needed: the role file for a new
/// data folder, and on a commons the founding invite and the steward key.
async fn run(config: Config) -> Result<(), String> {
    // Pages call the node's default commons by its name, not its address
    // (see `web::layout::host_label`).
    hic_commons::web::layout::name_default_commons(&config.share_default, &config.share_default_name);
    hic_commons::web::layout::name_nearby_commons(&config.share_nearby);
    let store = Store::open(&config.data_dir)
        .map_err(|e| format!("can't use the data folder {}: {e}", config.data_dir.display()))?;
    // Decide the folder's role: read what's there, apply the rule, then save
    // the decision for a new folder.
    let on_disk = role::inspect(store.root());
    let facts = role::Facts {
        saved: on_disk.saved,
        env: config.role_env.as_deref(),
        instance_label: &config.instance,
        has_members: on_disk.has_members,
    };
    let decision = role::decide(&facts, &store.root().display().to_string())?;
    if decision.guessed {
        eprintln!(
            "warning: guessing role \"commons\" from HIC_INSTANCE. This guess is deprecated; set HIC_ROLE=commons."
        );
    }
    if decision.save {
        role::save(store.root(), decision.role, now())?;
    }
    let role = decision.role;
    println!("hic-commons role: {}", role.as_str());
    if role == role::Role::Commons && !config.open_commons {
        // A brand-new commons makes a one-time founding invite for its first
        // member (decision record 0011), saved in the data folder.
        if vouching::needs_founding_invite(store.has_founding_record(), !store.remotes().is_empty()) {
            store.save_founding_code(&vouching::new_founding_code()).map_err(|e| e.to_string())?;
        }
        if let Some(code) = store.founding_code().map_err(|e| e.to_string())? {
            println!("hic-commons founding invite (one use, for the first member): {code}");
        }
        // The steward link: how whoever runs this commons opens the steward
        // view from another computer (decision record 0017). Made once, kept
        // in the data folder.
        if store.steward_key().map_err(|e| e.to_string())?.is_none() {
            store.save_steward_key(&vouching::new_steward_key()).map_err(|e| e.to_string())?;
        }
        if let Some(key) = store.steward_key().map_err(|e| e.to_string())? {
            for base in std::iter::once(&config.base_url).chain(&config.also_known_as) {
                println!("hic-commons steward link (keep private): {base}/steward?key={key}");
            }
        }
    }

    if config.exit_with_app {
        stop_when_the_app_is_gone();
    }
    let addrs: Vec<SocketAddr> =
        config.listen_addrs(role).into_iter().map(|ip| SocketAddr::new(ip, config.port)).collect();
    let state = Arc::new(app::AppState::new(config, role, store));
    if role == role::Role::Node {
        // Once at start-up: ask each commons we're waiting on whether we've been
        // listed (see waiting.rs; members can also press "Check now").
        let st = state.clone();
        tokio::spawn(async move {
            hic_commons::waiting::check_once(&st).await;
        });
        // For as long as the node runs: keep an outgoing connection open to
        // each commons holding one of our "Only while I'm here" cards, so
        // readers there can fetch the words (decision record 0021). The node
        // opens these itself; it still accepts nothing (decision record 0004).
        tokio::spawn(hic_commons::relay_node::run(state.clone()));
    }
    if role == role::Role::Commons && state.config.room {
        // While open to the room with a room code: answer "who is hosting
        // <name>?" from nodes on the Wi-Fi (decision record 0031).
        tokio::spawn(hic_commons::room_find::answer_finders(state.clone()));
    }
    // Usually one address. A server open to the room on the room's address
    // also listens on 127.0.0.1 for its owner (`Config::listen_addrs`):
    // every listener but the first runs on its own task, and the process
    // ends when the first one stops.
    let mut listeners = Vec::new();
    for addr in &addrs {
        let listener = tokio::net::TcpListener::bind(addr).await.map_err(|e| format!("can't listen on {addr}: {e}"))?;
        println!("hic-commons listening on {addr}");
        listeners.push(listener);
    }
    let router = app::router(state);
    for listener in listeners.split_off(1) {
        let service = router.clone().into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, service).await {
                eprintln!("hic-commons: a listener stopped: {e}");
            }
        });
    }
    let first = listeners.pop().ok_or("no address to listen on")?;
    // With connection info, so handlers can see the sender's address (rate
    // limits, and the door when open to the room).
    axum::serve(first, router.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|e| format!("server stopped: {e}"))
}

/// Stop this process as soon as stdin ends (decision record 0027).
///
/// The desktop app holds the writing end of our stdin for as long as it
/// runs. When the app ends for any reason, including a crash or a
/// force-quit that skips its own clean-up, the operating system closes that
/// end, so reading stdin returns "end of file", and we exit at once. That
/// stops a server open to the room from outliving the app. A plain `exit`
/// rather than a graceful shutdown: nobody is left to answer, and a long
/// poll could otherwise hold the port open for half a minute.
///
/// Nothing is printed on the way out: the app's end of our stdout has
/// closed too, and `println!` would panic on the broken pipe, stopping only
/// this thread and leaving the server running.
///
/// Runs on its own thread, because reading stdin blocks. Anything the app
/// writes to stdin is read and ignored.
fn stop_when_the_app_is_gone() {
    std::thread::spawn(|| {
        use std::io::{ErrorKind, Read};
        let mut stdin = std::io::stdin();
        let mut buffer = [0u8; 256];
        loop {
            match stdin.read(&mut buffer) {
                // End of file: the app's end of the pipe has closed.
                Ok(0) => break,
                Ok(_) => continue,
                // A signal arrived mid-read; that's not the app going away.
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                // Any other error means stdin is gone too.
                Err(_) => break,
            }
        }
        std::process::exit(0);
    });
}

/// Resolves on Ctrl-C, or on SIGTERM (what `docker stop` sends; the desktop
/// app stops its servers with SIGKILL, or by closing their stdin), so in-flight requests finish before the process exits.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}
