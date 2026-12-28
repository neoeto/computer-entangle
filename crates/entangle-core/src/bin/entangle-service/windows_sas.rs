use std::mem::{size_of, transmute};
use std::ptr::null_mut;

use entangle_core::system_service::SystemSas;
use entangle_proto::{SystemSasAvailability, SystemSasOutcome};
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, FreeLibrary, HMODULE,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
};
use windows_sys::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows_sys::core::{BOOL, w};

/// Constructed by the Service Control Manager entry point.
pub struct WindowsSas;

impl SystemSas for WindowsSas {
    fn availability(&self) -> SystemSasAvailability {
        match sas_preconditions() {
            Ok(()) if SasLibrary::load().is_some() => SystemSasAvailability::Available,
            Ok(()) => SystemSasAvailability::Unavailable,
            Err(status) => status,
        }
    }

    fn request(&self) -> SystemSasOutcome {
        let Some(library) = SasLibrary::load() else {
            return SystemSasOutcome::Unavailable(SystemSasAvailability::Unavailable);
        };
        if let Err(status) = sas_preconditions() {
            return SystemSasOutcome::Unavailable(status);
        }
        // FALSE requests SAS from the service context. Windows owns delivery and authentication.
        unsafe { (library.send_sas)(0) };
        SystemSasOutcome::Requested
    }
}

fn sas_preconditions() -> Result<(), SystemSasAvailability> {
    let mut policy = 0_u32;
    let mut length = size_of::<u32>() as u32;
    // Read the machine policy using the documented WinLogon ADMX key and DWORD type.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Policies\System"),
            w!("SoftwareSASGeneration"),
            RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6464KEY,
            null_mut(),
            (&mut policy as *mut u32).cast(),
            &mut length,
        )
    };
    match status {
        // WinLogon.admx defines 1 as Services and 3 as Services + Ease of Access.
        ERROR_SUCCESS if matches!(policy, 1 | 3) => {}
        ERROR_SUCCESS | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => {
            return Err(SystemSasAvailability::PolicyBlocked);
        }
        _ => return Err(SystemSasAvailability::Unavailable),
    }
    if unsafe { WTSGetActiveConsoleSessionId() } == u32::MAX {
        return Err(SystemSasAvailability::NoActiveConsole);
    }
    Ok(())
}

struct SasLibrary {
    module: HMODULE,
    send_sas: unsafe extern "system" fn(BOOL),
}

impl SasLibrary {
    fn load() -> Option<Self> {
        let module =
            unsafe { LoadLibraryExW(w!("sas.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            return None;
        }
        let Some(address) = (unsafe { GetProcAddress(module, c"SendSAS".as_ptr().cast()) }) else {
            unsafe { FreeLibrary(module) };
            return None;
        };
        // sas.h declares VOID SendSAS(BOOL). The module stays loaded for the call.
        let send_sas = unsafe {
            transmute::<unsafe extern "system" fn() -> isize, unsafe extern "system" fn(BOOL)>(
                address,
            )
        };
        Some(Self { module, send_sas })
    }
}

impl Drop for SasLibrary {
    fn drop(&mut self) {
        unsafe { FreeLibrary(self.module) };
    }
}
