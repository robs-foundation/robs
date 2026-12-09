//! Entry point for the `robs-setup` installer, hardware auto-configurator, and legacy
//! OBS Studio migration wizard.
//!
//! Dispatches CLI flags (`--help`, `--uninstall`, `--silent`, `--dry-run`) headlessly,
//! or launches the native Yami-themed `egui` wizard ([`robs_setup::run_wizard`]).
//! Release builds on Windows use the `windows` subsystem so no console window ever opens.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![warn(missing_docs)]

use std::path::PathBuf;
use std::process::ExitCode;

#[cfg(windows)]
use robs_setup::i18n as setup_i18n;
use robs_setup::{
    CliArgs, default_install_dir, execute_install, execute_uninstall, run_wizard,
};
use tracing_subscriber::EnvFilter;

/// Returns `true` when the currently running binary is named `uninstall.exe` (case-insensitive).
fn is_running_as_uninstaller() -> bool {
    std::env::current_exe().ok().is_some_and(|exe| {
        exe.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("uninstall.exe"))
    })
}

/// Resolves the target directory when uninstalling without `--install-dir`.
///
/// If running from an installed `uninstall.exe`, defaults to the directory containing
/// `uninstall.exe`; otherwise falls back to [`default_install_dir`].
fn resolve_uninstall_dir(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir;
    }

    if is_running_as_uninstaller() {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(parent) = exe.parent() {
                return parent.to_path_buf();
            }
        }
    }

    default_install_dir()
}

/// Displays a native Win32 MessageBox (no console window required) returning the Win32 button ID.
#[cfg(windows)]
fn show_windows_message_box(title: &str, message: &str, flags: u32) -> i32 {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(
            hwnd: *mut std::ffi::c_void,
            lp_text: *const u16,
            lp_caption: *const u16,
            u_type: u32,
        ) -> i32;
    }

    let mut title_w: Vec<u16> = title.encode_utf16().collect();
    title_w.push(0);
    let mut msg_w: Vec<u16> = message.encode_utf16().collect();
    msg_w.push(0);

    // SAFETY: Both pointers reference NUL-terminated UTF-16 buffers alive across the call.
    unsafe { MessageBoxW(std::ptr::null_mut(), msg_w.as_ptr(), title_w.as_ptr(), flags) }
}

/// Prompts the user to confirm uninstallation on Windows (returns `true` to proceed).
#[cfg(windows)]
fn confirm_uninstall_dialog(install_dir: &std::path::Path) -> bool {
    const MB_YESNO: u32 = 0x0000_0004;
    const MB_ICONQUESTION: u32 = 0x0000_0020;
    const MB_DEFBUTTON2: u32 = 0x0000_0100;
    const IDYES: i32 = 6;

    let lang = setup_i18n::detect_system_language();
    let msg = setup_i18n::uninstall_confirm_body(lang, install_dir);
    show_windows_message_box(
        setup_i18n::uninstall_confirm_title(lang),
        &msg,
        MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
    ) == IDYES
}

/// Displays the uninstall outcome dialog on Windows.
#[cfg(windows)]
fn show_uninstall_result_dialog(result: &Result<Vec<String>, String>) {
    const MB_OK: u32 = 0x0000_0000;
    const MB_ICONINFORMATION: u32 = 0x0000_0040;
    const MB_ICONERROR: u32 = 0x0000_0010;

    let lang = setup_i18n::detect_system_language();
    match result {
        Ok(_) => {
            show_windows_message_box(
                setup_i18n::uninstall_done_title(lang),
                setup_i18n::uninstall_done_body(lang),
                MB_OK | MB_ICONINFORMATION,
            );
        }
        Err(err) => {
            show_windows_message_box(
                setup_i18n::uninstall_failed_title(lang),
                &setup_i18n::uninstall_failed_body(lang, err),
                MB_OK | MB_ICONERROR,
            );
        }
    }
}

fn main() -> ExitCode {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .try_init();

    let args = match CliArgs::parse_env() {
        Ok(args) => args,
        Err(err) => {
            eprintln!("error: {err}\n");
            eprintln!("{}", CliArgs::usage());
            return ExitCode::from(2);
        }
    };

    if args.help {
        print!("{}", CliArgs::usage());
        return ExitCode::SUCCESS;
    }

    if args.uninstall || is_running_as_uninstaller() {
        let install_dir = resolve_uninstall_dir(args.install_dir);
        #[cfg(windows)]
        if !args.silent && !confirm_uninstall_dialog(&install_dir) {
            return ExitCode::SUCCESS;
        }

        let outcome = execute_uninstall(&install_dir);

        #[cfg(windows)]
        if !args.silent {
            show_uninstall_result_dialog(&outcome);
        }

        return match outcome {
            Ok(log) => {
                println!("=== ROBS Studio Uninstall ===");
                for line in log {
                    println!("  - {line}");
                }
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("Uninstall failed: {err}");
                ExitCode::FAILURE
            }
        };
    }

    let opts = args.to_install_options();

    if args.silent || args.dry_run {
        return match execute_install(&opts) {
            Ok(report) => {
                print!("{}", report.format_summary());
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("Installation failed: {err}");
                ExitCode::FAILURE
            }
        };
    }

    match run_wizard(opts) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Failed to launch ROBS Studio Setup GUI: {err}");
            ExitCode::FAILURE
        }
    }
}
