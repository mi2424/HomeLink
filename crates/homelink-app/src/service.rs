//! Unattended mode for a PC with no monitor or nobody at it.
//!
//! A Windows service starts with the PC, before anyone signs in. Services
//! cannot see the screen, so the service's only job is to keep one "agent"
//! running: this same program, started as SYSTEM inside the session that owns
//! the physical screen. The agent is the actual HomeLink device. Running as
//! SYSTEM is what lets it show and control the sign-in screen, the lock
//! screen, permission prompts and administrator windows.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use windows_service::service::{
    ServiceAccess, ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState,
    ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_service::{define_windows_service, service_dispatcher};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
use windows_sys::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary, TokenSessionId,
    TOKEN_ALL_ACCESS,
};
use windows_sys::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateProcessAsUserW, GetCurrentProcess, OpenProcessToken, TerminateProcess,
    WaitForSingleObject, CREATE_NO_WINDOW, PROCESS_INFORMATION, STARTUPINFOW,
};

pub const SERVICE_NAME: &str = "HomeLink";
/// What Windows reports when no session owns the screen (for a moment during
/// start-up and while users are switched).
const NO_SESSION: u32 = 0xFFFF_FFFF;

/// Machine-wide data: one identity for the PC, whoever is or is not signed in.
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("ProgramData").unwrap_or_else(|| "C:\\ProgramData".into());
    PathBuf::from(base).join("HomeLink")
}

/// Logs of the service and its agent. Unlike the rest of the data folder,
/// ordinary users may read these, so the diagnose tool can show them.
pub fn log_dir() -> PathBuf {
    data_dir().join("logs")
}

/// Where the agent saves received files: a folder every user of the PC can open.
pub fn receive_dir() -> PathBuf {
    let base = std::env::var_os("PUBLIC").unwrap_or_else(|| "C:\\Users\\Public".into());
    PathBuf::from(base).join("Downloads").join("HomeLink")
}

/// True when the HomeLink service is installed and not stopped.
pub fn is_active() -> bool {
    let Ok(manager) = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT) else {
        return false;
    };
    let Ok(service) = manager.open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS) else {
        return false;
    };
    service.query_status().is_ok_and(|s| s.current_state != ServiceState::Stopped)
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

struct Agent {
    process: HANDLE,
    session: u32,
}

impl Agent {
    fn is_running(&self) -> bool {
        // SAFETY: the handle is owned by this struct and still open.
        unsafe { WaitForSingleObject(self.process, 0) == WAIT_TIMEOUT }
    }

    fn stop(self) {
        // SAFETY: as above; the handle is closed exactly once, here.
        unsafe {
            TerminateProcess(self.process, 0);
            WaitForSingleObject(self.process, 3000);
            CloseHandle(self.process);
        }
    }
}

/// Starts the agent as SYSTEM inside `session`.
fn start_agent(exe: &Path, session: u32) -> Result<Agent> {
    // SAFETY: plain Win32 calls; every handle opened here is closed here,
    // except the process handle, which the returned Agent owns.
    unsafe {
        let mut own: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own) == 0 {
            bail!("cannot open the service's own token: {}", std::io::Error::last_os_error());
        }
        let mut token: HANDLE = std::ptr::null_mut();
        let copied = DuplicateTokenEx(
            own, TOKEN_ALL_ACCESS, std::ptr::null(), SecurityImpersonation, TokenPrimary, &mut token,
        );
        let copy_error = std::io::Error::last_os_error();
        CloseHandle(own);
        if copied == 0 {
            bail!("cannot copy the token: {copy_error}");
        }
        // The copy is SYSTEM like the service, but placed in the session with the screen.
        if SetTokenInformation(token, TokenSessionId, &session as *const u32 as *const _, 4) == 0 {
            let e = std::io::Error::last_os_error();
            CloseHandle(token);
            bail!("cannot move the token to session {session}: {e}");
        }

        let mut desktop = wide("winsta0\\default");
        let mut command = wide(&format!("\"{}\" --agent", exe.display()));
        let mut startup: STARTUPINFOW = std::mem::zeroed();
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        startup.lpDesktop = desktop.as_mut_ptr();
        let mut info: PROCESS_INFORMATION = std::mem::zeroed();
        let started = CreateProcessAsUserW(
            token,
            std::ptr::null(),
            command.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NO_WINDOW,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut info,
        );
        let start_error = std::io::Error::last_os_error();
        CloseHandle(token);
        if started == 0 {
            bail!("cannot start the agent in session {session}: {start_error}");
        }
        CloseHandle(info.hThread);
        Ok(Agent { process: info.hProcess, session })
    }
}

/// Presses Ctrl+Alt+Del the one way Windows allows software to: a service
/// asking through sas.dll. Needs the "software secure attention" policy,
/// which the installer turns on for services.
fn send_secure_attention() {
    // SAFETY: SendSAS takes one BOOL and returns nothing; the library stays loaded.
    unsafe {
        let library = LoadLibraryW(wide("sas.dll").as_ptr());
        if library.is_null() {
            tracing::warn!("Ctrl+Alt+Del: sas.dll is not available on this Windows");
            return;
        }
        match GetProcAddress(library, c"SendSAS".as_ptr() as *const u8) {
            Some(function) => {
                let send_sas: unsafe extern "system" fn(i32) = std::mem::transmute(function);
                send_sas(0);
                tracing::info!("Ctrl+Alt+Del sent");
            }
            None => tracing::warn!("Ctrl+Alt+Del: SendSAS was not found"),
        }
    }
}

define_windows_service!(ffi_service_main, service_main);

fn service_main(_arguments: Vec<OsString>) {
    if let Err(e) = serve() {
        tracing::error!("the service stopped with an error: {e:#}");
    }
}

fn serve() -> Result<()> {
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let handler = move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = stop_tx.send(());
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let status = service_control_handler::register(SERVICE_NAME, handler)?;
    let report = |state, accepts| {
        status.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: accepts,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::default(),
            process_id: None,
        })
    };
    report(ServiceState::Running, ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN)?;
    tracing::info!("service running");

    // The agent raises this signal when a viewer asks for Ctrl+Alt+Del. Only
    // SYSTEM and administrators can open it.
    // SAFETY: the name is NUL-terminated; the handle lives as long as the service.
    let attention = unsafe {
        CreateEventW(std::ptr::null(), 0, 0, wide(homelink_screen::sas::EVENT_NAME).as_ptr())
    };
    let exe = std::env::current_exe().context("cannot find this program's own path")?;
    let mut agent: Option<Agent> = None;
    let mut last_problem = String::new();
    loop {
        // SAFETY: no arguments, no preconditions.
        let session = unsafe { WTSGetActiveConsoleSessionId() };
        let keep = agent.as_ref().is_some_and(|a| a.is_running() && a.session == session);
        if !keep {
            if let Some(old) = agent.take() {
                tracing::info!(session = old.session, "stopping the agent (it ended, or the screen moved to another session)");
                old.stop();
            }
            if session != NO_SESSION {
                match start_agent(&exe, session) {
                    Ok(started) => {
                        tracing::info!(session, "agent started");
                        last_problem.clear();
                        agent = Some(started);
                    }
                    Err(e) => {
                        // Logged once per distinct problem, not once a second.
                        let problem = format!("{e:#}");
                        if problem != last_problem {
                            tracing::error!("{problem}");
                            last_problem = problem;
                        }
                    }
                }
            }
        }
        // About a second between checks (also the pause before a restart),
        // spent listening for a Ctrl+Alt+Del request.
        let mut stopping = false;
        for _ in 0..5 {
            if stop_rx.try_recv().is_ok() {
                stopping = true;
                break;
            }
            // SAFETY: the handle was created above; a null handle just fails the wait.
            if !attention.is_null() && unsafe { WaitForSingleObject(attention, 200) } == 0 {
                send_secure_attention();
            } else if attention.is_null() {
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        if stopping {
            break;
        }
    }

    if let Some(agent) = agent.take() {
        agent.stop();
    }
    tracing::info!("service stopped");
    report(ServiceState::Stopped, ServiceControlAccept::empty())?;
    Ok(())
}

/// Entry point for `homelink --service`. Only Windows' service manager can start it this way.
pub fn run() -> Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)
        .map_err(|e| anyhow!("this option is for Windows' service manager only ({e})"))
}
