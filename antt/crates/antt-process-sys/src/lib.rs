// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! Small platform boundary for process-level operations used by AnTT.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;
