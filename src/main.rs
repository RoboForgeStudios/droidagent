mod adb;
mod control;
mod mcp;
mod policy;
mod video;
mod web;

use anyhow::Result;
use clap::{Parser, Subcommand};
use control::AgentRuntime;
use policy::Policy;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(
    name = "droidagent",
    version = "2.0.0",
    about = "Standalone scrcpy-level 60 FPS Android Mirror, AI Studio & Semantic MCP Runtime"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Open premium 60 FPS GPU WebCodecs mirror + AI Studio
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
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8765)]
        port: u16,
        #[arg(long)]
        policy: Option<PathBuf>,
        /// Open in a regular browser tab instead of a chromeless desktop app window
        #[arg(long)]
        browser: bool,
        /// Do not auto-open a window (serve HTTP/WS only)
        #[arg(long)]
        no_open: bool,
    },
    /// Run native zero-dependency stdio MCP server (17 tools, inline JPEG)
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

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Doctor => {
            println!("droidagent   : v2.0.0 (native Rust single binary)");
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
            mcp::run_mcp_stdio().await?;
        }
        Commands::Mirror {
            serial,
            display_id,
            max_size,
            bit_rate,
            max_fps,
            host,
            port,
            policy,
            browser,
            no_open,
        } => {
            let pol = match policy {
                Some(ref p) => Policy::from_toml(p)?,
                None => Policy::from_env(),
            };
            let rt = AgentRuntime::start(
                serial.as_deref(),
                display_id,
                max_size,
                bit_rate,
                max_fps,
                pol,
            )
            .await?;
            let (bound_port, _srv) = web::start_web_server(rt.clone(), &host, port).await?;
            let url = format!("http://{host}:{bound_port}");
            println!(
                "droidagent 2.0 live at {url}  (serial={}, {}x{}, {} fps H.264)",
                rt.session.serial, rt.session.width, rt.session.height, max_fps
            );
            println!("Shortcuts: Right-click=Back | Middle-click=Home | Wheel=Scroll | Tab=AI Studio | Ctrl+C=Quit");

            if !no_open {
                // Fit desktop app window tightly to exact device aspect ratio (zero wasted sidebars!)
                let content_h = 880.0f64;
                let content_w = (rt.session.width as f64 / rt.session.height.max(1) as f64) * content_h;
                let win_w = content_w.round() as u32 + 16; // Windows border compensation
                let win_h = content_h as u32 + 39;         // Windows titlebar height
                web::launch_desktop_window(&url, win_w.clamp(340, 1280), win_h, browser);
            }

            tokio::signal::ctrl_c().await?;
            println!("\nShutting down droidagent...");
        }
        Commands::Bench { serial } => {
            let t0 = Instant::now();
            let rt = AgentRuntime::start(
                serial.as_deref(),
                0,
                0,
                8_000_000,
                60,
                Policy::default(),
            )
            .await?;
            let connect_ms = t0.elapsed().as_secs_f64() * 1000.0;
            let got = rt.video.wait_first_frame(Duration::from_secs(3)).await;
            let first_frame_ms = t0.elapsed().as_secs_f64() * 1000.0;
            println!("connect={connect_ms:.1}ms | first_decoded_frame={first_frame_ms:.1}ms (ok={got})");

            // Warm UI dump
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

            // JPEG grab from live H.264 stream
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

            // 30s RAM ring buffer clip export
            let t_clip = Instant::now();
            let clip = rt.video.export_clip_h264(15)?;
            println!(
                "clip_save (RAM H.264): {:.2}ms | size={} B",
                t_clip.elapsed().as_secs_f64() * 1000.0,
                clip.len()
            );

            let meta = rt.video.meta();
            println!(
                "video meta: enc={}x{} dev={}x{} frame_id={} fps={} bitrate={}kbps",
                meta.enc_width,
                meta.enc_height,
                meta.device_width,
                meta.device_height,
                meta.frame_id,
                meta.fps,
                meta.bitrate_kbps
            );
        }
    }
    Ok(())
}
