// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Windows virtual-memory implementation for AppendVec reservations.
//! Reserve address space as PAGE_NOACCESS, then commit writable chunks on demand.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};

const CHUNK: usize = 64 << 20;
const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_RELEASE: u32 = 0x8000;
const PAGE_NOACCESS: u32 = 0x01;
const PAGE_READWRITE: u32 = 0x04;

#[repr(C)]
struct SystemInfo {
    processor_architecture: u16,
    reserved: u16,
    page_size: u32,
    minimum_application_address: *mut c_void,
    maximum_application_address: *mut c_void,
    active_processor_mask: usize,
    number_of_processors: u32,
    processor_type: u32,
    allocation_granularity: u32,
    processor_level: u16,
    processor_revision: u16,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualAlloc(address: *mut c_void, size: usize, allocation_type: u32, protect: u32) -> *mut c_void;
    fn VirtualFree(address: *mut c_void, size: usize, free_type: u32) -> i32;
    fn GetSystemInfo(info: *mut SystemInfo);
    fn GetLastError() -> u32;
}

/// Why a reservation failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReserveError {
    Refused { bytes: usize, errno: i32 },
    CommitRefused { bytes: usize, errno: i32 },
    TooLarge,
    NoRoom,
}

impl std::fmt::Display for ReserveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {
            ReserveError::Refused { bytes, errno } => {
                if bytes >= 1 << 30 {
                    write!(f, "cannot reserve {:.1} GiB of virtual address space: {}", bytes as f64 / (1u64 << 30) as f64, std::io::Error::from_raw_os_error(errno))
                } else {
                    write!(f, "cannot reserve {} MiB of virtual address space: {}", bytes.div_ceil(1 << 20), std::io::Error::from_raw_os_error(errno))
                }
            }
            ReserveError::CommitRefused { bytes, errno } => write!(
                f,
                "cannot commit {} MiB of virtual memory: {}",
                bytes.div_ceil(1 << 20),
                std::io::Error::from_raw_os_error(errno)
            ),
            ReserveError::TooLarge => write!(f, "reservation size overflows the address space"),
            ReserveError::NoRoom => write!(f, "there is no room for the kernel's built-in definitions"),
        }
    }
}

impl std::error::Error for ReserveError {}

/// Windows does not expose a direct RLIMIT_AS equivalent through this crate.
pub fn address_space_limit() -> Option<usize> {
    None
}

/// One reserved address range, committed in writable chunks as the writer advances.
pub(crate) struct Region {
    start: NonNull<u8>,
    len: usize,
    writable: AtomicUsize,
}

impl Region {
    pub(crate) fn reserve(bytes: usize, align: usize) -> Result<Region, ReserveError> {
        let page = page_size();
        assert!(align <= page, "alignment {align} above the page size {page}");
        assert_eq!(CHUNK % page, 0, "CHUNK is not a whole number of pages");

        let len = bytes.max(1)
            .checked_add(page - 1)
            .ok_or(ReserveError::TooLarge)?
            / page * page;
        if len > isize::MAX as usize {
            return Err(ReserveError::TooLarge);
        }

        // SAFETY: request an unused address range from the Windows virtual-memory manager.
        // PAGE_NOACCESS ensures no page can be touched before it is committed.
        let p = unsafe {
            VirtualAlloc(std::ptr::null_mut(), len, MEM_RESERVE, PAGE_NOACCESS)
        };
        if p.is_null() {
            return Err(ReserveError::Refused { bytes: len, errno: last_error() });
        }
        let start = NonNull::new(p.cast::<u8>()).expect("VirtualAlloc returned null after success");
        Ok(Region { start, len, writable: AtomicUsize::new(0) })
    }

    pub(crate) fn start(&self) -> NonNull<u8> {
        self.start
    }

    #[inline]
    pub(crate) fn ensure_writable(&self, upto: usize) -> Result<(), i32> {
        let have = self.writable.load(Ordering::Relaxed);
        if upto <= have {
            return Ok(());
        }
        assert!(upto <= self.len, "asked to commit bytes past the reservation's end");
        let want = upto.div_ceil(CHUNK).saturating_mul(CHUNK).min(self.len);
        // SAFETY: the requested range is page-aligned, lies inside this Region's reservation,
        // and is committed read/write before the sole writer accesses it.
        let p = unsafe {
            VirtualAlloc(
                self.start.as_ptr().add(have).cast(),
                want - have,
                MEM_COMMIT,
                PAGE_READWRITE,
            )
        };
        if p.is_null() {
            return Err(last_error());
        }
        self.writable.store(want, Ordering::Relaxed);
        Ok(())
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        // SAFETY: this is the exact base address returned by MEM_RESERVE; MEM_RELEASE requires size 0.
        let ok = unsafe { VirtualFree(self.start.as_ptr().cast(), 0, MEM_RELEASE) };
        debug_assert_ne!(ok, 0, "VirtualFree(MEM_RELEASE) failed: {}", last_error());
    }
}

fn page_size() -> usize {
    let mut info = std::mem::MaybeUninit::<SystemInfo>::uninit();
    // SAFETY: GetSystemInfo initializes the complete SYSTEM_INFO structure.
    unsafe { GetSystemInfo(info.as_mut_ptr()) };
    // SAFETY: the structure was initialized by GetSystemInfo.
    let size = unsafe { info.assume_init().page_size as usize };
    if size == 0 { 4096 } else { size }
}

fn last_error() -> i32 {
    // SAFETY: GetLastError has no preconditions and returns the calling thread's last error.
    unsafe { GetLastError() as i32 }
}
