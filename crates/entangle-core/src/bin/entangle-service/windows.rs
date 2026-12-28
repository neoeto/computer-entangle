use std::ffi::c_void;
use std::io;
use std::ptr::null_mut;
use std::sync::OnceLock;

use entangle_core::system_service::{SystemService, SystemServiceDirectory};
use tokio::sync::Notify;
use windows_sys::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_SPECIFIC_ERROR};
use windows_sys::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP,
    SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING,
    SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING,
    SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus,
    StartServiceCtrlDispatcherW,
};

use crate::windows_sas::WindowsSas;

const NAME: &str = "ComputerEntangleService";
static DIRECTORY: OnceLock<SystemServiceDirectory> = OnceLock::new();
static STOP: Notify = Notify::const_new();

pub fn dispatch(directory: SystemServiceDirectory) -> io::Result<()> {
    DIRECTORY
        .set(directory)
        .map_err(|_| io::Error::other("Service already initialized"))?;
    let mut name: Vec<u16> = NAME.encode_utf16().chain([0]).collect();
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SCM calls service_main while the dispatcher owns this table.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    let name: Vec<u16> = NAME.encode_utf16().chain([0]).collect();
    let status = unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(control), null_mut()) };
    if status.is_null() {
        return;
    }

    let result = run(status);
    if let Err(error) = &result {
        tracing::error!(%error, "System service failed");
    }
    let _ = report(status, SERVICE_STOPPED, result.is_err());
}

fn run(status: SERVICE_STATUS_HANDLE) -> Result<(), Box<dyn std::error::Error>> {
    report(status, SERVICE_START_PENDING, false)?;
    let directory = DIRECTORY
        .get()
        .ok_or_else(|| io::Error::other("Missing service directory"))?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let service = SystemService::bind_default(directory.clone())?.with_sas(WindowsSas);
        report(status, SERVICE_RUNNING, false)?;
        service
            .run(
                async {
                    STOP.notified().await;
                    let _ = report(status, SERVICE_STOP_PENDING, false);
                },
                true,
            )
            .await;
        Ok(())
    })
}

unsafe extern "system" fn control(
    action: u32,
    _event: u32,
    _event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match action {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            STOP.notify_one();
            0
        }
        SERVICE_CONTROL_INTERROGATE => 0,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

fn report(handle: SERVICE_STATUS_HANDLE, state: u32, failed: bool) -> io::Result<()> {
    let pending = matches!(state, SERVICE_START_PENDING | SERVICE_STOP_PENDING);
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        },
        dwWin32ExitCode: if failed {
            ERROR_SERVICE_SPECIFIC_ERROR
        } else {
            0
        },
        dwServiceSpecificExitCode: u32::from(failed),
        dwCheckPoint: u32::from(pending),
        dwWaitHint: if pending { 5000 } else { 0 },
    };
    if unsafe { SetServiceStatus(handle, &status) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
