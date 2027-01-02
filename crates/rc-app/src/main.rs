#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;

use gpui::{
    px, size, App, AppContext, Bounds, DisplayId, Global, Point, TitlebarOptions, WindowBounds,
    WindowOptions,
};
use gpui_component::Root;
use rc_core::{
    load_toml_or_default, AppConfig, HotlistConfig, KeymapConfig, PersistedTabsFile, PortablePaths,
    WindowStartMode,
};
use rc_platform::{InstanceMessage, SingleInstanceGuard};
use rc_ui::RustCommanderWorkspace;

/// Keeps the background Tokio runtime and single-instance IPC socket alive for the entire process.
struct AppResources {
    _rt: tokio::runtime::Runtime,
    _guard: Option<SingleInstanceGuard>,
}

impl Global for AppResources {}

struct CliArgs {
    config_dir: Option<PathBuf>,
    new_window: bool,
    select: bool,
    new_tab: bool,
    paths: Vec<PathBuf>,
}

fn strip_wrapping_quotes(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .unwrap_or(s)
}

fn normalize_cli_path(raw: &str) -> Option<PathBuf> {
    let cleaned = strip_wrapping_quotes(raw);
    #[cfg(windows)]
    let normalized = {
        // Strip the `\.` sentinel added by Windows default_fm for drive roots (`C:\.`).
        if let Some(base) = cleaned.strip_suffix(r"\.") {
            if base.len() == 2 && base.as_bytes()[1] == b':' {
                format!(r"{base}\")
            } else {
                base.to_string()
            }
        } else {
            cleaned.to_string()
        }
    };
    #[cfg(not(windows))]
    let normalized = cleaned.to_string();
    (!normalized.is_empty()).then(|| PathBuf::from(normalized))
}

fn parse_args() -> CliArgs {
    let mut args = std::env::args().skip(1);
    let mut config_dir = None;
    let mut new_window = false;
    let mut select = false;
    let mut new_tab = false;
    let mut after_double_dash = false;
    let mut paths = Vec::new();
    while let Some(arg) = args.next() {
        if after_double_dash {
            if let Some(p) = normalize_cli_path(&arg) {
                paths.push(p);
            }
            continue;
        }
        let lower = arg.to_ascii_lowercase();
        if arg == "--" {
            after_double_dash = true;
            continue;
        }
        match arg.as_str() {
            "--config-dir" => {
                if let Some(p) = args.next() {
                    config_dir = Some(PathBuf::from(p));
                }
            }
            _ if arg.starts_with("--config-dir=") => {
                let rest = strip_wrapping_quotes(&arg["--config-dir=".len()..]);
                if !rest.is_empty() {
                    config_dir = Some(PathBuf::from(rest));
                }
            }
            "--new-window" => new_window = true,
            "--select" | "-s" => select = true,
            "--new-tab" | "-t" => new_tab = true,
            "/S" | "/s" if cfg!(windows) => select = true,
            "/T" | "/t" if cfg!(windows) => new_tab = true,
            "/O" | "/o" if cfg!(windows) => {} // Single-instance is already the default behavior.
            _ if lower.starts_with("--select=") => {
                select = true;
                if let Some(p) = normalize_cli_path(&arg["--select=".len()..]) {
                    paths.push(p);
                }
            }
            _ if cfg!(windows)
                && (lower.starts_with("/select,") || lower.starts_with("/select=")) =>
            {
                select = true;
                if let Some(p) = normalize_cli_path(&arg["/select,".len()..]) {
                    paths.push(p);
                }
            }
            _ => {
                if let Some(p) = normalize_cli_path(&arg) {
                    paths.push(p);
                }
            }
        }
    }
    CliArgs {
        config_dir,
        new_window,
        select,
        new_tab,
        paths,
    }
}

fn initial_window_bounds(config: &AppConfig, cx: &App) -> (WindowBounds, Option<DisplayId>) {
    let geo = config.window_geometry;
    let w = if geo.width.is_finite() {
        geo.width.clamp(640.0, 7680.0)
    } else {
        1280.0
    };
    let h = if geo.height.is_finite() {
        geo.height.clamp(420.0, 4320.0)
    } else {
        800.0
    };
    let centered = Bounds::centered(None, size(px(w), px(h)), cx);

    let (restore_bounds, display_id) = if let (Some(x), Some(y)) = (geo.x, geo.y) {
        if !x.is_finite() || !y.is_finite() {
            (centered, None)
        } else {
            let candidate = Bounds::new(Point { x: px(x), y: px(y) }, size(px(w), px(h)));
            let best_display = cx
                .displays()
                .into_iter()
                .filter_map(|d| {
                    let db = d.bounds();
                    let dx0 = f32::from(db.origin.x);
                    let dy0 = f32::from(db.origin.y);
                    let dx1 = dx0 + f32::from(db.size.width);
                    let dy1 = dy0 + f32::from(db.size.height);
                    let overlap_x = (x + w).min(dx1) - x.max(dx0);
                    let overlap_y = (y + h).min(dy1) - y.max(dy0);
                    (overlap_x >= 80.0 && overlap_y >= 60.0)
                        .then(|| (overlap_x * overlap_y, d.id()))
                })
                .max_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, id)| id);
            if best_display.is_some() {
                (candidate, best_display)
            } else {
                (centered, None)
            }
        }
    } else {
        (centered, None)
    };

    let wb = if config.window_start_mode == WindowStartMode::AlwaysMaximized || geo.maximized {
        WindowBounds::Maximized(restore_bounds)
    } else {
        WindowBounds::Windowed(restore_bounds)
    };
    (wb, display_id)
}

fn init_portable_logging(paths: &PortablePaths) {
    let _ = paths.ensure_dirs();
    let log_file = paths.logs_dir.join("rustcommander.log");
    let panic_log = log_file.clone();
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&panic_log)
        {
            let _ = writeln!(f, "PANIC: {info}");
        }
        prev_hook(info);
    }));

    if let Ok(file) = OpenOptions::new().create(true).append(true).open(&log_file) {
        let _ = tracing_subscriber::fmt()
            .with_writer(std::sync::Mutex::new(file))
            .with_ansi(false)
            .try_init();
    } else {
        let _ = tracing_subscriber::fmt().try_init();
    }
}

fn main() {
    let cli = parse_args();
    let exe_path = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    let paths = PortablePaths::resolve(&exe_path, cli.config_dir).ensure_writable();

    // Single-instance enforcement unless `--new-window` is explicitly requested.
    // Run this before creating log files or installing the panic hook so secondary
    // CLI forwarding invocations exit cleanly with zero log contention.
    let mut persist_enabled = !cli.new_window;
    let mut ipc_err: Option<String> = None;
    let mut instance_guard = if cli.new_window {
        None
    } else {
        match SingleInstanceGuard::acquire_or_forward(
            &paths.config_dir,
            &InstanceMessage {
                paths: cli.paths.clone(),
                select: cli.select,
                new_tab: cli.new_tab,
            },
        ) {
            Ok(Some(guard)) => Some(guard),
            Ok(None) => return, // Forwarded CLI paths to active window; exit cleanly.
            Err(e) => {
                ipc_err = Some(e.to_string());
                persist_enabled = false;
                None
            }
        }
    };
    init_portable_logging(&paths);
    if let Some(err) = ipc_err {
        tracing::warn!(error = %err, "single-instance IPC unavailable; disabling config persistence to avoid concurrent clobber");
    }

    let config: AppConfig = load_toml_or_default(&paths.config_file());
    let hotlist: HotlistConfig = load_toml_or_default(&paths.hotlist_file());
    let keymap: KeymapConfig = load_toml_or_default(&paths.keymap_file());
    let tabs = load_toml_or_default::<PersistedTabsFile>(&paths.tabs_file()).into_persisted();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("rc-worker")
        .build()
        .expect("failed to start tokio runtime");
    let rt_handle = rt.handle().clone();

    let initial_paths = cli.paths;
    let initial_select = cli.select;
    let initial_new_tab = cli.new_tab;
    let incoming_rx = instance_guard.as_mut().and_then(|g| g.take_incoming());

    gpui_platform::application()
        .with_assets(gpui_kit_assets::AllAssets)
        .run(move |cx| {
            cx.set_global(AppResources {
                _rt: rt,
                _guard: instance_guard,
            });
            rc_ui::init_ui(cx);
            // Exit the process when the last window closes so clicking the Dock icon
            // on macOS never gets stuck on a windowless running app.
            cx.on_window_closed(|cx, _window_id| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();

            let paths_c = paths.clone();
            let config_c = config.clone();
            let hotlist_c = hotlist.clone();
            let keymap_c = keymap.clone();
            let tabs_c = tabs.clone();
            let initial_paths_c = initial_paths.clone();
            let rt_h = rt_handle.clone();

            let (window_bounds, display_id) = initial_window_bounds(&config_c, cx);
            let wants_maximized = matches!(window_bounds, WindowBounds::Maximized(_));
            // On macOS, GPUI implements `WindowBounds::Maximized` via an async
            // `[NSWindow zoom:nil]`. Because `zoom:` is a toggle, if the restored frame
            // already matches `screen.visibleFrame` (or AppKit treats it as zoomed), the
            // window opens maximized and then immediately toggles back down. Open windowed
            // on macOS and explicitly set the frame to `screen.visibleFrame()` instead.
            let open_bounds = if cfg!(target_os = "macos") && wants_maximized {
                WindowBounds::Windowed(window_bounds.get_bounds())
            } else {
                window_bounds
            };
            // On Windows, gpui shows a window at its restore size first and only then posts
            // the maximize request, which causes a visible flash from small to maximized.
            // Create it hidden and show it synchronously via SetWindowPlacement once the
            // first frame has been drawn.
            let start_hidden = cfg!(target_os = "windows");
            let options = WindowOptions {
                window_bounds: Some(open_bounds),
                display_id,
                titlebar: Some(TitlebarOptions {
                    title: Some("RustCommander".into()),
                    ..Default::default()
                }),
                focus: true,
                show: !start_hidden,
                ..Default::default()
            };

            cx.spawn(async move |cx| {
                let window_handle = cx
                    .open_window(options, move |window, cx| {
                        let view = cx.new(|cx| {
                            RustCommanderWorkspace::new(
                                config_c,
                                paths_c,
                                hotlist_c,
                                keymap_c,
                                tabs_c,
                                initial_paths_c,
                                initial_select,
                                initial_new_tab,
                                incoming_rx,
                                persist_enabled,
                                rt_h,
                                window,
                                cx,
                            )
                        });
                        cx.new(|cx| Root::new(view, window, cx))
                    })
                    .await
                    .expect("failed to open RustCommander window");
                #[cfg(target_os = "macos")]
                if wants_maximized {
                    let mut ns_view: Option<isize> = None;
                    if let Err(err) = window_handle.update(cx, |_, window, _| {
                        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                        if let Ok(handle) = HasWindowHandle::window_handle(window) {
                            if let RawWindowHandle::AppKit(appkit) = handle.as_raw() {
                                ns_view = Some(appkit.ns_view.as_ptr() as isize);
                            }
                        }
                    }) {
                        tracing::warn!(
                            error = %err,
                            "failed to access macOS window handle for startup maximize"
                        );
                    }
                    if let Some(view) = ns_view {
                        rc_platform::maximize_window_macos(view);
                    }
                }
                if start_hidden {
                    let mut native_hwnd: Option<isize> = None;
                    if let Err(err) = window_handle.update(cx, |_, window, _| {
                        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                        match HasWindowHandle::window_handle(window) {
                            Ok(handle) => {
                                if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                                    native_hwnd = Some(win32.hwnd.get());
                                }
                            }
                            Err(e) => {
                                tracing::warn!(
                                    error = %e,
                                    "failed to extract native window handle for startup placement"
                                );
                            }
                        }
                    }) {
                        tracing::warn!(
                            error = %err,
                            "failed to access window handle after open_window"
                        );
                    }
                    if let Some(hwnd) = native_hwnd {
                        rc_platform::show_window_startup_sync(hwnd, wants_maximized, true);
                    } else if let Err(err) =
                        window_handle.update(cx, |_, window, _| window.activate_window())
                    {
                        tracing::warn!(error = %err, "failed to activate window as fallback");
                    }
                }
            })
            .detach();
        });
}
