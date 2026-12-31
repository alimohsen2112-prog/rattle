// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

#[cfg(windows)]
#[path = "reserve_windows.rs"]
mod imp;

#[cfg(not(windows))]
#[path = "reserve_unix.rs"]
mod imp;

pub use imp::{ReserveError, address_space_limit};
pub(crate) use imp::Region;
