#![allow(unsafe_code)]
#![deny(unsafe_op_in_unsafe_fn)]

// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Windows virtual-memory layer for AnTT's address-space arenas.

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{Region, address_space, commit_at, decommit_at, page_size};

#[cfg(not(windows))]
mod not_windows {
    pub struct Region;
    impl Region {
        pub fn reserve(_: usize, _: Option<usize>) -> Option<Self> { None }
        pub fn base(&self) -> *mut u8 { std::ptr::null_mut() }
        pub fn commit(&self, _: usize, _: usize) -> bool { false }
    }
    pub fn address_space() -> usize { usize::MAX }
    pub fn commit_at(_: *mut u8, _: usize) -> bool { false }
    pub fn decommit_at(_: *mut u8, _: usize) -> bool { false }
    pub fn page_size() -> usize { 4096 }
}
#[cfg(not(windows))]
pub use not_windows::{Region, address_space, commit_at, decommit_at, page_size};
