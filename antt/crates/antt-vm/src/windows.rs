// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

use std::ffi::c_void;
use std::ptr::NonNull;

const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_DECOMMIT: u32 = 0x4000;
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
}

/// Owns one complete reserved range. Pages may be committed and decommitted independently.
pub struct Region {
    base: NonNull<u8>,
    len: usize,
}

// SAFETY: Region uniquely owns its reserved address range; moving ownership between threads
// does not change the mapping, and shared access is not enabled by this implementation.
unsafe impl Send for Region {}

impl Region {
    /// Reserve at any free address, or at the exact address supplied.
    pub fn reserve(bytes: usize, at: Option<usize>) -> Option<Self> {
        let page = page_size();
        let len = bytes.max(1).checked_add(page - 1)? / page * page;
        if len > isize::MAX as usize { return None; }
        let address = at.unwrap_or(0) as *mut c_void;
        if let Some(wanted) = at {
            if wanted % allocation_granularity() != 0 { return None; }
        }
        // SAFETY: MEM_RESERVE obtains an unused virtual range; PAGE_NOACCESS prevents access before commit.
        let p = unsafe { VirtualAlloc(address, len, MEM_RESERVE, PAGE_NOACCESS) };
        let p = NonNull::new(p.cast::<u8>())?;
        if let Some(wanted) = at {
            if p.as_ptr() as usize != wanted {
                // SAFETY: p is the exact base returned by MEM_RESERVE.
                unsafe { VirtualFree(p.as_ptr().cast(), 0, MEM_RELEASE) };
                return None;
            }
        }
        Some(Self { base: p, len })
    }

    pub fn base(&self) -> *mut u8 { self.base.as_ptr() }

    pub fn commit(&self, offset: usize, bytes: usize) -> bool {
        if bytes == 0 { return true; }
        let page = page_size();
        let Some(rounded) = bytes.checked_add(page - 1).map(|n| n / page * page) else { return false; };
        let Some(end) = offset.checked_add(rounded) else { return false; };
        if end > self.len || offset % page != 0 {
            return false;
        }
        commit_at(self.base.as_ptr().wrapping_add(offset), rounded)
    }
}

impl Drop for Region {
    fn drop(&mut self) {
        // SAFETY: this is the exact MEM_RESERVE base; MEM_RELEASE requires size 0.
        let _ = unsafe { VirtualFree(self.base.as_ptr().cast(), 0, MEM_RELEASE) };
    }
}

/// Commit page-aligned pages in an existing reservation.
pub fn commit_at(address: *mut u8, bytes: usize) -> bool {
    if bytes == 0 { return true; }
    let page = page_size();
    if (address as usize) % page != 0 || bytes % page != 0 { return false; }
    // SAFETY: callers identify a page-aligned range inside an existing reservation.
    !unsafe { VirtualAlloc(address.cast(), bytes, MEM_COMMIT, PAGE_READWRITE) }.is_null()
}

/// Decommit pages without releasing their address reservation. A later commit returns zero-filled pages.
pub fn decommit_at(address: *mut u8, bytes: usize) -> bool {
    if bytes == 0 { return true; }
    let page = page_size();
    if (address as usize) % page != 0 || bytes % page != 0 { return false; }
    // SAFETY: callers identify committed pages inside an owned reservation.
    unsafe { VirtualFree(address.cast(), bytes, MEM_DECOMMIT) != 0 }
}

pub fn page_size() -> usize {
    let mut info = std::mem::MaybeUninit::<SystemInfo>::uninit();
    // SAFETY: GetSystemInfo initializes the complete structure.
    unsafe { GetSystemInfo(info.as_mut_ptr()) };
    // SAFETY: the structure was initialized immediately above.
    let n = unsafe { info.assume_init().page_size as usize };
    if n == 0 { 4096 } else { n }
}

fn allocation_granularity() -> usize {
    let mut info = std::mem::MaybeUninit::<SystemInfo>::uninit();
    // SAFETY: GetSystemInfo initializes the complete structure.
    unsafe { GetSystemInfo(info.as_mut_ptr()) };
    // SAFETY: the structure was initialized immediately above.
    let n = unsafe { info.assume_init().allocation_granularity as usize };
    if n == 0 { 65536 } else { n }
}

/// Approximate user-mode virtual-address range; Windows has no direct RLIMIT_AS equivalent here.
pub fn address_space() -> usize {
    let mut info = std::mem::MaybeUninit::<SystemInfo>::uninit();
    // SAFETY: GetSystemInfo initializes the complete structure.
    unsafe { GetSystemInfo(info.as_mut_ptr()) };
    // SAFETY: the structure was initialized immediately above.
    let info = unsafe { info.assume_init() };
    (info.maximum_application_address as usize)
        .saturating_sub(info.minimum_application_address as usize)
        .saturating_add(1)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservation_commit_decommit_and_recommit_work() {
        let page = page_size();
        assert!(page.is_power_of_two());

        let region = Region::reserve(page * 3, None).expect("reserve three pages");
        let base = region.base();
        assert_eq!(base as usize % page, 0);

        assert!(region.commit(0, page * 3));
        // SAFETY: all three pages have been committed read/write by the owning Region.
        unsafe {
            base.write(0x5A);
            base.add(page).write(0xA5);
        }
        // SAFETY: the same committed locations were written above and remain committed.
        unsafe {
            assert_eq!(base.read(), 0x5A);
            assert_eq!(base.add(page).read(), 0xA5);
        }

        assert!(!region.commit(page * 3, page));
        assert!(!region.commit(1, page));

        assert!(decommit_at(base, page));
        assert!(region.commit(0, page));
        // Windows guarantees newly committed anonymous pages are zero-initialized.
        // SAFETY: the first page was recommitted immediately above.
        unsafe { assert_eq!(base.read(), 0) };
    }

    #[test]
    fn direct_operations_reject_unaligned_ranges() {
        let page = page_size();
        let region = Region::reserve(page * 2, None).expect("reserve two pages");
        let base = region.base();

        assert!(!commit_at(base.wrapping_add(1), page));
        assert!(!commit_at(base, page - 1));
        assert!(!decommit_at(base.wrapping_add(1), page));
        assert!(!decommit_at(base, page - 1));
    }

    #[test]
    fn zero_length_operations_are_noops() {
        let region = Region::reserve(page_size(), None).expect("reserve one page");
        assert!(region.commit(usize::MAX, 0));
        assert!(commit_at(std::ptr::null_mut(), 0));
        assert!(decommit_at(std::ptr::null_mut(), 0));
    }
}
