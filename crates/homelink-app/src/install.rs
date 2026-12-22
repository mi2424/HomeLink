//! `homelink --install` and `--uninstall`: sets a PC up for unattended use,
//! or undoes it. Both need administrator rights and ask for them.

use std::ffi::OsString;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use homelink_core::store::{self, Store};
use homelink_core::util;
use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl, ServiceFailureActions,
    ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceState, ServiceType,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

use crate::service::{self, SERVICE_NAME};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const FIREWALL_RULE: &str = "HomeLink";
const SAS_POLICY_KEY: &str = "HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System";

fn program_dir() -> PathBuf {
    let base = std::env::var_os("ProgramFiles").unwrap_or_else(|| "C:\\Program Files".into());
    PathBuf::from(base).join("HomeLink")
}

/// Runs a Windows tool without flashing a console window. Returns its output.
fn tool(program: &str, args: &[&str]) -> Result<String> {
    let output = std::process::Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .with_context(|| format!("cannot run {program}"))?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !output.status.success() {
        bail!("{program} {} failed: {text}", args.join(" "));
    }
    Ok(text)
}

/// Opens the service manager with the right to add services; fails for a
/// non-administrator.
fn manager() -> windows_service::Result<ServiceManager> {
    ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
}

/// Starts this program again with the same option, asking Windows for
/// administrator rights. Returns false if the user said no.
fn relaunch_as_admin(option: &str) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let Ok(exe) = std::env::current_exe() else { return false };
    let (verb, file, args) = (wide("runas"), wide(&exe.to_string_lossy()), wide(option));
    // SAFETY: all strings are NUL-terminated and outlive the call.
    let result = unsafe {
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), args.as_ptr(), std::ptr::null(), 1)
    };
    // By this API's convention, values above 32 mean success.
    result as isize > 32
}

fn stop_and_wait(manager: &ServiceManager) -> Result<bool> {
    let access = ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE;
    let Ok(existing) = manager.open_service(SERVICE_NAME, access) else {
        return Ok(false);
    };
    if existing.query_status()?.current_state != ServiceState::Stopped {
        let _ = existing.stop();
        let started = Instant::now();
        while existing.query_status()?.current_state != ServiceState::Stopped {
            if started.elapsed() > Duration::from_secs(20) {
                bail!("the running HomeLink service did not stop");
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    Ok(true)
}

/// Ends every other HomeLink on this PC: an open window, or an agent left behind.
fn stop_other_instances() {
    let not_me = format!("PID ne {}", std::process::id());
    let _ = tool("taskkill", &["/F", "/IM", "homelink.exe", "/FI", &not_me]);
    std::thread::sleep(Duration::from_millis(500));
}

/// The identity and pairings made in the window live in the user's profile.
/// The service uses a machine-wide folder; the first install moves a copy
/// there so the PC keeps its ID and stays paired.
fn prepare_data(notes: &mut Vec<String>) -> Result<Store> {
    let target = service::data_dir();
    std::fs::create_dir_all(&target)?;
    let config = target.join("config.json");
    if !config.exists() {
        let personal = store::default_data_dir().join("config.json");
        if personal.exists() {
            std::fs::copy(&personal, &config).context("cannot copy this PC's identity")?;
        }
    }
    // The folder holds this PC's private key: only SYSTEM and administrators may read it.
    let folder = target.to_string_lossy().to_string();
    if let Err(e) = tool(
        "icacls",
        &[&folder, "/inheritance:r", "/grant:r", "*S-1-5-18:(OI)(CI)F", "/grant:r", "*S-1-5-32-544:(OI)(CI)F"],
    ) {
        notes.push(format!("Could not lock down the data folder: {e}"));
    }
    // Logs hold no secrets and are worth reading when something goes wrong.
    let logs = service::log_dir();
    std::fs::create_dir_all(&logs)?;
    let _ = tool("icacls", &[&logs.to_string_lossy(), "/grant:r", "*S-1-5-32-545:(OI)(CI)R"]);
    Store::load_or_create(&target)
}

fn install_steps() -> Result<String> {
    let manager = manager().context("administrator rights are needed")?;
    let mut notes: Vec<String> = Vec::new();

    stop_and_wait(&manager)?;
    stop_other_instances();

    // 1. The program, in a place that does not move.
    let source = std::env::current_exe()?;
    let dir = program_dir();
    let exe = dir.join("homelink.exe");
    std::fs::create_dir_all(&dir)?;
    if !same_file(&source, &exe) {
        std::fs::copy(&source, &exe)
            .with_context(|| format!("cannot copy the program to {}", exe.display()))?;
    }

    // 2. Identity and pairings.
    let store = prepare_data(&mut notes)?;
    let id = util::device_id(&store.public_key()?);
    let paired = store.config.trusted.len();

    // 3. The service: starts with Windows, restarts if it ever fails.
    let info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from("HomeLink"),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe.clone(),
        launch_arguments: vec![OsString::from("--service")],
        dependencies: vec![],
        account_name: None, // SYSTEM
        account_password: None,
    };
    let access = ServiceAccess::CHANGE_CONFIG | ServiceAccess::START | ServiceAccess::QUERY_STATUS;
    let installed = match manager.open_service(SERVICE_NAME, access) {
        Ok(existing) => {
            existing.change_config(&info)?;
            existing
        }
        Err(_) => manager.create_service(&info, access)?,
    };
    installed.set_description(
        "Lets paired PCs on the home network view and control this PC and send it files, even when nobody is signed in.",
    )?;
    let restart = ServiceAction { action_type: ServiceActionType::Restart, delay: Duration::from_secs(5) };
    if let Err(e) = installed.update_failure_actions(ServiceFailureActions {
        reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(3600)),
        reboot_msg: None,
        command: None,
        actions: Some(vec![restart.clone(), restart.clone(), restart]),
    }) {
        notes.push(format!("Could not set automatic restart: {e}"));
    }

    // 4. Firewall: let other PCs reach it, on any kind of network.
    let _ = tool("netsh", &["advfirewall", "firewall", "delete", "rule", &format!("name={FIREWALL_RULE}")]);
    let program = format!("program={}", exe.display());
    if let Err(e) = tool(
        "netsh",
        &["advfirewall", "firewall", "add", "rule", &format!("name={FIREWALL_RULE}"), "dir=in", "action=allow", &program, "enable=yes", "profile=any"],
    ) {
        notes.push(format!("Could not open the firewall: {e}"));
    }

    // Lets the service press Ctrl+Alt+Del when a viewer asks for it.
    if let Err(e) = tool("reg", &["add", SAS_POLICY_KEY, "/v", "SoftwareSASGeneration", "/t", "REG_DWORD", "/d", "1", "/f"]) {
        notes.push(format!("Ctrl+Alt+Del from another PC will not work: {e}"));
    }

    // 5. A sleeping PC cannot be reached.
    for setting in ["standby-timeout-ac", "hibernate-timeout-ac"] {
        if let Err(e) = tool("powercfg", &["/change", setting, "0"]) {
            notes.push(format!("Could not turn off sleep ({setting}): {e}"));
        }
    }

    installed.start::<&str>(&[]).context("the service was installed but did not start")?;

    let mut message = format!(
        "HomeLink is installed and running in the background.\n\n\
         It starts by itself when this PC is switched on, before anyone signs in.\n\n\
         This PC's ID: {}\nPaired PCs: {}",
        util::format_id(&id),
        paired
    );
    if paired == 0 {
        message.push_str(
            "\n\nThis PC is not paired with any other PC yet, and pairing needs the window. \
             Run uninstall.bat, open HomeLink, pair, then run install.bat again.",
        );
    }
    for note in notes {
        message.push_str("\n\nNote: ");
        message.push_str(&note);
    }
    Ok(message)
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn uninstall_steps() -> Result<String> {
    let manager = manager().context("administrator rights are needed")?;
    let existed = stop_and_wait(&manager)?;
    if existed {
        manager.open_service(SERVICE_NAME, ServiceAccess::DELETE)?.delete()?;
    }
    stop_other_instances();
    let _ = tool("netsh", &["advfirewall", "firewall", "delete", "rule", &format!("name={FIREWALL_RULE}")]);

    let _ = tool("reg", &["delete", SAS_POLICY_KEY, "/v", "SoftwareSASGeneration", "/f"]);

    // Pairings made while installed go back to the window's own folder, so
    // opening the window shows the same ID and the same paired PCs.
    let machine = service::data_dir().join("config.json");
    let personal = store::default_data_dir();
    let mut kept = "";
    if machine.exists() && std::fs::create_dir_all(&personal).is_ok() {
        if std::fs::copy(&machine, personal.join("config.json")).is_ok() {
            kept = " Its ID and paired PCs were kept.";
        }
    }
    Ok(if existed {
        format!("HomeLink no longer runs in the background on this PC.{kept}\n\nSleep settings were left as they are.")
    } else {
        "HomeLink was not installed as a background service on this PC.".to_string()
    })
}

/// Runs install or uninstall, elevating first if needed. Returns the text to show the user.
pub fn run(install: bool) -> Result<Option<String>> {
    let option = if install { "--install" } else { "--uninstall" };
    if manager().is_err() {
        // Not an administrator yet: Windows asks, and the elevated copy does the work.
        return if relaunch_as_admin(option) {
            Ok(None)
        } else {
            Err(anyhow!("Administrator permission was not given, so nothing was changed."))
        };
    }
    let message = if install { install_steps()? } else { uninstall_steps()? };
    tracing::info!("{}", message.replace('\n', " "));
    Ok(Some(message))
}
