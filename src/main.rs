mod adb;
mod control;
mod decoder;
mod diagnostics;
mod mcp;
mod native_mirror;
mod policy;
mod video;
mod web;
mod yuv_gl;

use anyhow::Result;
use clap::{Parser, Subcommand};
use control::AgentRuntime;
use policy::Policy;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(
    name = "droidagent",
    version = "1.0.9",
    about = "Zero-DLL Native GPU Android Mirror, Floating Phone Silhouette, Inspector & 23-tool MCP Server"
)]
struct Cli {
    /// Subcommand to run. When omitted (e.g. double-clicked or pinned to the Windows taskbar),
    /// launches the native GPU mirror directly just like scrcpy.
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Open native GPU mirror window (zero browser, zero black bars, Ctrl+S copies screenshot to clipboard)
    Mirror {
        #[arg(short, long)]
        serial: Option<String>,
        #[arg(long, default_value_t = 0)]
        display_id: u32,
        #[arg(long, default_value_t = 0)]
        max_size: u32,
        #[arg(long, default_value_t = 12_000_000)]
        bit_rate: u32,
        #[arg(long, default_value_t = 60)]
        max_fps: u32,
        #[arg(long)]
        policy: Option<PathBuf>,
        /// Use optional Web/WebCodecs mirror (useful over SSH/CI) instead of native GPU window
        #[arg(long)]
        web: bool,
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8765)]
        port: u16,
        /// Do not auto-open browser window (only with --web)
        #[arg(long)]
        no_open: bool,
    },
    /// Run native zero-dependency stdio MCP server (23 tools: AI Diagnose, Motion 2x2, Logcat, Vitals, inline JPEG)
    Mcp,
    /// List connected USB/Wi-Fi devices and emulators
    Devices,
    /// Check adb, connected devices & embedded server JAR
    Doctor,
    /// Run live latency & H.264 stream benchmark on the connected device
    Bench {
        #[arg(short, long)]
        serial: Option<String>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    // 2 async worker threads are plenty for 2 sockets & MCP (saves RAM & context switches vs 16+)
    let tokio_rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;

    let command = cli.command.unwrap_or(Commands::Mirror {
        serial: None,
        display_id: 0,
        max_size: 0,
        bit_rate: 12_000_000,
        max_fps: 60,
        policy: None,
        web: false,
        host: "127.0.0.1".into(),
        port: 8765,
        no_open: false,
    });

    match command {
        Commands::Doctor => {
            println!("droidagent   : v1.0.9 (Zero-Copy GPU mirror + Inspector + 23-tool MCP)");
            println!("Embedded JAR : {} bytes", adb::SERVER_JAR_BYTES.len());
            match adb::find_adb() {
                Ok(p) => {
                    println!("adb          : {}", p.display());
                    let devs = adb::list_devices(&p)?;
                    if devs.is_empty() {
                        println!("Devices      : none");
                    } else {
                        for d in devs {
                            println!(
                                "Device       : {} ({}, state={}, model={})",
                                d.serial, d.kind, d.state, d.model
                            );
                        }
                    }
                }
                Err(e) => println!("adb          : MISSING ({e})"),
            }
        }
        Commands::Devices => {
            let adb = adb::find_adb()?;
            let devs = adb::list_devices(&adb)?;
            println!("{}", serde_json::to_string_pretty(&devs)?);
        }
        Commands::Mcp => {
            tokio_rt.block_on(mcp::run_mcp_stdio())?;
        }
        Commands::Mirror {
            serial,
            display_id,
            max_size,
            bit_rate,
            max_fps,
            policy,
            web,
            host,
            port,
            no_open,
        } => {
            let pol = match policy {
                Some(ref p) => Policy::from_toml(p)?,
                None => Policy::from_env(),
            };
            let rt = tokio_rt.block_on(AgentRuntime::start(
                serial.as_deref(),
                display_id,
                max_size,
                bit_rate,
                max_fps,
                pol,
            ))?;

            if web {
                tokio_rt.block_on(async move {
                    let (bound_port, _srv) = web::start_web_server(rt.clone(), &host, port).await?;
                    let url = format!("http://{host}:{bound_port}");
                    println!(
                        "droidagent Web Mirror live at {url} (serial={}, {}x{}, {} fps H.264)",
                        rt.session.serial, rt.session.width, rt.session.height, max_fps
                    );
                    if !no_open {
                        let content_h = 880.0f64;
                        let content_w = (rt.session.width as f64 / rt.session.height.max(1) as f64) * content_h;
                        web::launch_desktop_window(&url, (content_w.round() as u32 + 16).clamp(340, 1280), content_h as u32 + 39, false);
                    }
                    tokio::signal::ctrl_c().await?;
                    Ok::<(), anyhow::Error>(())
                })?;
            } else {
                println!(
                    "droidagent Native GPU Mirror (serial={}, {}x{}, {} fps H.264)",
                    rt.session.serial, rt.session.width, rt.session.height, max_fps
                );
                println!("Shortcuts: Ctrl+S=Copy Screenshot | Ctrl+V=Paste | Right-click=Back | Middle=Home | F11=Fullscreen | Tab=Studio");
                let res = native_mirror::run_native_mirror(rt, tokio_rt.handle().clone());
                // Avoid hanging in tokio::Runtime::drop when background adb/socket tasks are winding down
                tokio_rt.shutdown_timeout(Duration::from_millis(200));
                res?;
                std::process::exit(0);
            }
        }
        Commands::Bench { serial } => {
            tokio_rt.block_on(async move {
                let t0 = Instant::now();
                let rt = AgentRuntime::start(
                    serial.as_deref(),
                    0,
                    0,
                    12_000_000,
                    60,
                    Policy::default(),
                )
                .await?;
                let connect_ms = t0.elapsed().as_secs_f64() * 1000.0;
                let got = rt.video.wait_first_frame(Duration::from_secs(3)).await;
                let first_frame_ms = t0.elapsed().as_secs_f64() * 1000.0;
                println!("connect={connect_ms:.1}ms | first_decoded_frame={first_frame_ms:.1}ms (ok={got})");

                // Benchmark on-demand RGBA8 snapshot (used only for Ctrl+S clipboard copy)
                let t_rgba = Instant::now();
                let res = rt.video.grab_rgba_snapshot();
                println!(
                    "clipboard RGBA8 snapshot (on-demand): {:.2}ms (ok={})",
                    t_rgba.elapsed().as_secs_f64() * 1000.0,
                    res.is_some()
                );

                let t_u0 = Instant::now();
                let u0 = rt.ui_dump(250, 25).await?;
                println!(
                    "ui.dump #1 (cold): {:.2}ms | pkg={} count={}",
                    t_u0.elapsed().as_secs_f64() * 1000.0,
                    u0.get("pkg").and_then(|v| v.as_str()).unwrap_or(""),
                    u0.get("count").and_then(|v| v.as_u64()).unwrap_or(0)
                );
                let mut ui_ms = Vec::new();
                for _ in 0..10 {
                    let ts = Instant::now();
                    let _ = rt.ui_dump(250, 25).await?;
                    ui_ms.push(ts.elapsed().as_secs_f64() * 1000.0);
                }
                ui_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
                println!("ui.dump warm (10x): median={:.2}ms", ui_ms[ui_ms.len() / 2]);

                let mut jpg_ms = Vec::new();
                let mut jpg_len = 0usize;
                for _ in 0..10 {
                    let ts = Instant::now();
                    let (j, _) = rt.video.grab_jpeg(75, 1080)?;
                    jpg_len = j.len();
                    jpg_ms.push(ts.elapsed().as_secs_f64() * 1000.0);
                }
                jpg_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
                println!(
                    "frame grab_jpeg from live H.264 (10x): median={:.2}ms | size={} B",
                    jpg_ms[jpg_ms.len() / 2],
                    jpg_len
                );

                let t_clip = Instant::now();
                let clip = rt.video.export_clip_h264(15)?;
                println!(
                    "clip_save (RAM H.264): {:.2}ms | size={} B",
                    t_clip.elapsed().as_secs_f64() * 1000.0,
                    clip.len()
                );

                let meta = rt.video.meta();
                println!(
                    "video meta: decoder={} enc={}x{} dev={}x{} frame_id={} fps={} bitrate={}kbps",
                    meta.decoder_name,
                    meta.enc_width,
                    meta.enc_height,
                    meta.device_width,
                    meta.device_height,
                    meta.frame_id,
                    meta.fps,
                    meta.bitrate_kbps
                );
                Ok::<(), anyhow::Error>(())
            })?;
        }
    }
    Ok(())
}
