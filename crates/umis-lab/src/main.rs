//! `umis-lab`: a lattice Boltzmann world on an in-process network of STARK provers, with a web
//! dashboard (`docs/lab.md`).
//!
//! ```sh
//! cargo run --release -p umis-lab -- --port 18432           # then open http://127.0.0.1:18432
//! ```

mod attacks;
mod engine;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use clap::Parser;
use engine::{Control, LabConfig, SharedRef};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, RwLock};

#[derive(Parser, Debug)]
struct Args {
    #[arg(long, default_value_t = 18432)]
    port: u16,
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
    /// Zones `x,y`.
    #[arg(long, default_value = "6,4")]
    region: String,
    #[arg(long, default_value_t = 32)]
    n: u32,
    /// `mock`, `test` or `p100`.
    #[arg(long, default_value = "test")]
    proof: String,
    #[arg(long, default_value_t = 8)]
    provers: usize,
    /// Worker threads (≤ 8).
    #[arg(long, default_value_t = 8)]
    threads: usize,
    #[arg(long, default_value_t = 300)]
    preroll: u32,
    #[arg(long, default_value_t = 2)]
    proof_lag: u64,
    /// Generations per commitment (= slots per leaf proof): 2, 4 or 8.
    #[arg(long, default_value_t = 8)]
    slots_per_commit: u64,
    #[arg(long, default_value_t = 7)]
    seed: u64,
    /// Start playing at once.
    #[arg(long)]
    play: bool,
    /// Headless: step this many zone slots, print a line per frame and exit (benchmarks, CI).
    #[arg(long)]
    headless: Option<u64>,
}

#[derive(Clone)]
struct App {
    shared: SharedRef,
    tx: Arc<Mutex<Sender<Control>>>,
}

const INDEX: &str = include_str!("../web/index.html");
const APP_JS: &str = include_str!("../web/app.js");
const STYLE: &str = include_str!("../web/style.css");

fn main() {
    // glibc keeps one malloc arena per thread and holds freed proof buffers (GBs each) in them:
    // P100 runs peaked at 75 GB RSS. Two arenas keep the peak near the live set.
    if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
        use std::os::unix::process::CommandExt;
        let exe = std::env::current_exe().expect("exe");
        let err = std::process::Command::new(exe).args(std::env::args_os().skip(1)).env("MALLOC_ARENA_MAX", "2").exec();
        eprintln!("umis-lab: re-exec failed: {err}");
    }
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| "error".into());
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::new(filter)).init();
    let a = Args::parse();
    let region: Vec<i32> = a.region.split(',').filter_map(|x| x.trim().parse().ok()).collect();
    let cfg = LabConfig {
        region: [region.first().copied().unwrap_or(6), region.get(1).copied().unwrap_or(4)],
        n: a.n,
        proof: a.proof.clone(),
        provers: a.provers,
        threads: a.threads.min(8),
        preroll: a.preroll,
        proof_lag: a.proof_lag,
        seed: a.seed,
        slots_per_commit: a.slots_per_commit,
        ..LabConfig::default()
    };
    if let Err(e) = cfg.validate() {
        eprintln!("umis-lab: {e}");
        std::process::exit(2);
    }
    let shared: SharedRef = Arc::new(RwLock::new(engine::Shared::default()));
    let (tx, rx) = std::sync::mpsc::channel();
    {
        let shared = shared.clone();
        let cfg = cfg.clone();
        std::thread::Builder::new()
            .name("lab-engine".into())
            .stack_size(64 << 20)
            .spawn(move || engine::run(shared, rx, cfg))
            .expect("engine thread");
    }
    if let Some(steps) = a.headless {
        headless(shared, tx, steps);
        return;
    }
    if a.play {
        tx.send(Control::Play).ok();
    }
    let app = App { shared, tx: Arc::new(Mutex::new(tx)) };
    let router = Router::new()
        .route("/", get(|| async { Html(INDEX) }))
        .route("/app.js", get(|| async { ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], APP_JS) }))
        .route("/style.css", get(|| async { ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], STYLE) }))
        .route("/api/meta", get(meta))
        .route("/api/status", get(status))
        .route("/api/frames", get(frames))
        .route("/api/field/{i}", get(field))
        .route("/api/diff/{i}", get(diff))
        .route("/api/ghost/{i}", get(ghost))
        .route("/api/cell/{i}", get(cell))
        .route("/api/control", post(control))
        .with_state(app);
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().expect("runtime");
    rt.block_on(async move {
        let addr = format!("{}:{}", a.host, a.port);
        let listener = tokio::net::TcpListener::bind(&addr).await.expect("bind");
        println!("umis-lab: http://{addr}");
        axum::serve(listener, router).await.expect("serve");
    });
}

fn headless(shared: SharedRef, tx: Sender<Control>, steps: u64) {
    while shared.read().expect("shared").frames.is_empty() {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if let Ok(s) = std::env::var("LAB_SCENARIO") {
        tx.send(Control::Scenario { name: s }).ok();
    }
    tx.send(Control::Step { count: Some(steps) }).ok();
    let mut seen = 0;
    loop {
        std::thread::sleep(std::time::Duration::from_millis(200));
        let s = shared.read().expect("shared");
        for f in &s.frames[seen..] {
            let div: u32 = f.zones.iter().map(|z| z.divergence).sum();
            let proven = f.zones.iter().map(|z| z.proven_to).min().unwrap_or(0);
            let tip = f.zones.iter().map(|z| z.tip_slot).max().unwrap_or(0);
            println!(
                "frame {:4} step {:4} {:6} ms rss {:5} MB tip {:4} proven≥{:4} fin {:3} divergence {:5} jobs {:2}{}",
                f.idx,
                f.step,
                f.step_ms,
                f.rss_mb,
                tip,
                proven,
                f.finalized_slot,
                div,
                f.nodes.iter().map(|n| n.jobs.len()).sum::<usize>(),
                f.events
                    .iter()
                    .filter(|e| e.kind != "proven")
                    .map(|e| format!("\n    [{}] {}", e.kind, e.text))
                    .collect::<String>()
            );
            if std::env::var("LAB_TIPS").is_ok() {
                println!(
                    "    tips {:?}",
                    f.zones.iter().take(6).map(|z| (z.tip_slot, z.generation)).collect::<Vec<_>>()
                );
            }
            for a in &f.attacks {
                if a.step + 1 == f.step {
                    println!("    attack #{} {} → {}", a.id, a.title, a.status);
                }
            }
        }
        seen = s.frames.len();
        if s.frames.last().is_some_and(|f| f.step > steps) {
            for a in &s.frames.last().expect("frame").attacks {
                println!(
                    "ledger #{} {} zone {:?} node {:?} slot {:?}: {}",
                    a.id, a.title, a.zone, a.node, a.slot, a.status
                );
                for (g, n) in &a.notes {
                    println!("    gen {g}: {n}");
                }
            }
            return;
        }
    }
}

async fn meta(State(app): State<App>) -> Response {
    let s = app.shared.read().expect("shared");
    axum::Json(serde_json::json!({ "meta": s.meta, "status": s.status })).into_response()
}

async fn status(State(app): State<App>) -> Response {
    let s = app.shared.read().expect("shared");
    axum::Json(&s.status).into_response()
}

#[derive(serde::Deserialize)]
struct Range {
    from: Option<usize>,
    to: Option<usize>,
}

async fn frames(State(app): State<App>, Query(r): Query<Range>) -> Response {
    let s = app.shared.read().expect("shared");
    let from = r.from.unwrap_or(0).min(s.frames.len());
    let to = r.to.unwrap_or(usize::MAX).min(s.frames.len()).min(from + 400);
    let list: Vec<&engine::Frame> = s.frames[from..to].iter().map(|f| f.as_ref()).collect();
    axum::Json(serde_json::json!({ "world_id": s.status.world_id, "from": from, "frames": list })).into_response()
}

fn bytes(b: Option<Arc<Vec<u8>>>) -> Response {
    match b {
        Some(b) => ([(header::CONTENT_TYPE, "application/octet-stream")], b.as_ref().clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn field(State(app): State<App>, Path(i): Path<usize>) -> Response {
    let b = app.shared.read().expect("shared").frames.get(i).map(|f| f.field.clone());
    bytes(b)
}

async fn diff(State(app): State<App>, Path(i): Path<usize>) -> Response {
    let b = app.shared.read().expect("shared").frames.get(i).and_then(|f| f.diff.clone());
    bytes(b)
}

async fn ghost(State(app): State<App>, Path(i): Path<usize>) -> Response {
    let b = app.shared.read().expect("shared").frames.get(i).and_then(|f| f.ghost.clone());
    bytes(b)
}

#[derive(serde::Deserialize)]
struct Xy {
    x: usize,
    y: usize,
}

async fn cell(State(app): State<App>, Path(i): Path<usize>, Query(q): Query<Xy>) -> Response {
    let s = app.shared.read().expect("shared");
    let (Some(m), Some(f)) = (s.meta.as_ref(), s.frames.get(i)) else { return StatusCode::NOT_FOUND.into_response() };
    match engine::cell_info(m, f, q.x, q.y) {
        Some(v) => axum::Json(v).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn control(State(app): State<App>, axum::Json(c): axum::Json<Control>) -> Response {
    let ok = app.tx.lock().expect("tx").send(c).is_ok();
    if ok { StatusCode::NO_CONTENT.into_response() } else { StatusCode::SERVICE_UNAVAILABLE.into_response() }
}
