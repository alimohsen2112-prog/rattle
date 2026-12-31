// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Windows implementations of AnTT's process-level operations.
//! Windows has no POSIX process groups, signals, or transparent huge-page
//! policy, so each operation is implemented according to its Windows contract.

#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn, clippy::undocumented_unsafe_blocks)]

use std::io::IsTerminal;
use std::os::windows::io::AsRawHandle;

const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const WAIT_TIMEOUT: u32 = 258;
const ERROR_ACCESS_DENIED: u32 = 5;

type Handle = *mut std::ffi::c_void;

#[repr(C)]
struct FileTime {
    low: u32,
    high: u32,
}

#[repr(C)]
struct ByHandleFileInformation {
    file_attributes: u32,
    creation_time: FileTime,
    last_access_time: FileTime,
    last_write_time: FileTime,
    volume_serial_number: u32,
    file_size_high: u32,
    file_size_low: u32,
    number_of_links: u32,
    file_index_high: u32,
    file_index_low: u32,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn ExitProcess(exit_code: u32) -> !;
    fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> Handle;
    fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
    fn CloseHandle(handle: Handle) -> i32;
    fn GetLastError() -> u32;
    fn GetFileInformationByHandle(handle: Handle, info: *mut ByHandleFileInformation) -> i32;

}


/// The stable identity of an open file: volume serial number and 64-bit file index.
/// This remains the same across renames while distinguishing a replacement file.
pub fn file_identity(file: &std::fs::File) -> std::io::Result<(u32, u64)> {
    let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::uninit();
    // SAFETY: the File keeps its valid kernel handle alive for this call, and info is writable.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as Handle, info.as_mut_ptr()) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: GetFileInformationByHandle succeeded and initialized the complete structure.
    let info = unsafe { info.assume_init() };
    let index = (u64::from(info.file_index_high) << 32) | u64::from(info.file_index_low);
    Ok((info.volume_serial_number, index))
}

/// End this process immediately with the given status, without Rust destructors.
pub fn exit_now(code: u8) -> ! {
    // SAFETY: ExitProcess terminates this process and does not return.
    unsafe { ExitProcess(u32::from(code)) }
}

/// Windows' stable Rust toolchain exposes no stable allocation-error hook.
/// Keep this operation explicit but inert: allocation failure follows the
/// platform allocator/runtime's normal abort path instead of pretending we
/// can reliably classify every abort as out-of-memory.
pub fn exit_where_memory_ran_out(_code: u8, _says: &'static str) {}

/// Normal Windows allocations do not use transparent huge pages. Large pages
/// are explicit allocations, so there is no process-wide setting to disable.
pub fn no_huge_pages() {}

/// Windows has no POSIX foreground-process-group model. Treat a process as
/// backgrounded when stderr is not attached to a terminal.
pub fn is_a_background_job() -> bool {
    !std::io::stderr().is_terminal()
}

/// Whether a process with this id exists now. A process that exists but denies
/// access is counted as alive, matching the POSIX EPERM behavior.
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    // SAFETY: OpenProcess only acquires a handle to the requested process.
    let handle = unsafe {
        OpenProcess(
            SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        )
    };
    if handle.is_null() {
        // SAFETY: GetLastError reads the calling thread's last-error value.
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    }
    // SAFETY: a zero-time wait only checks whether this process handle is signaled.
    let state = unsafe { WaitForSingleObject(handle, 0) };
    // SAFETY: handle was returned by OpenProcess and is closed exactly once here.
    unsafe { CloseHandle(handle) };
    state == WAIT_TIMEOUT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_alive() {
        assert!(pid_alive(std::process::id()));
    }

    #[test]
    fn file_identity_is_stable_for_an_open_handle() {
        let file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        let first = file_identity(&file).unwrap();
        assert_eq!(first, file_identity(&file).unwrap());
    }

    #[test]
    fn zero_is_not_a_process_id() {
        assert!(!pid_alive(0));
    }

    #[test]
    fn huge_page_policy_is_safe_to_call() {
        no_huge_pages();
    }

    #[test]
    fn background_status_matches_terminal_attachment() {
        assert_eq!(is_a_background_job(), !std::io::stderr().is_terminal());
    }
}
