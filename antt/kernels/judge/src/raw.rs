// Copyright 2026 Anthropic PBC
// SPDX-License-Identifier: Apache-2.0

//! The file with the `unsafe` code, four calls of which term.rs answers for: memory that is reserved whole and committed as it is touched.

use crate::globals::Globals;
use crate::limit::{Limit, Meter, limit, stack_address};
use crate::machine::{Machine, Memory};
use std::cell::Cell;
use std::marker::PhantomData;
use std::ops::Range;
use std::sync::atomic::Ordering::{Relaxed, Release};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize};
use std::sync::{Arc, Mutex};
#[cfg(windows)]
use antt_vm::Region;

#[cfg(test)]
mod tests;

/// Miri has not these three: what the system may do is done here.
#[cfg(miri)]
mod libc {
    pub use ::libc::*;

    pub const MAP_NORESERVE: c_int = 0;

    pub unsafe fn getrlimit(_: __rlimit_resource_t, limit: *mut rlimit) -> c_int {
        // SAFETY: the caller's.
        unsafe { (*limit).rlim_cur = RLIM_INFINITY };
        0
    }

    /// Of pages that are free to be taken, every other one is.
    pub unsafe fn madvise(at: *mut c_void, len: usize, how: c_int) -> c_int {
        let (page, step) = (super::page(), if how == MADV_FREE { 2 } else { 1 });
        for k in (0..len / page)
            .step_by(step)
            .filter(|_| how != MADV_POPULATE_WRITE)
        {
            // SAFETY: the caller's.
            unsafe { at.byte_add(k * page).write_bytes(0, page) };
        }
        0
    }
}

/// The bytes that the process may map, or those that it may write if they are fewer.
pub fn address_space() -> usize {
    #[cfg(windows)]
    { antt_vm::address_space() }
    #[cfg(unix)]
    {
        let [all, written] = [libc::RLIMIT_AS, libc::RLIMIT_DATA].map(|resource| {
            let mut limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: it writes to limit alone.
            unsafe { libc::getrlimit(resource, &mut limit) };
            limit.rlim_cur as usize
        });
        all.min(written)
    }
}

/// Whether the process may map less than 64 TiB.
pub fn is_short() -> bool {
    (address_space() as u64) < 1 << 46
}

/// One of 2,048 addresses that lie 32 GiB apart. None at 32 bits.
fn roomy(k: usize) -> Option<usize> {
    usize::try_from((1u64 << 45) + ((k as u64 % 2048) << 35)).ok()
}

/// What Linux alone offers: a mapping at one address or none, pages that read as zero once they are given back, and
/// pages asked for ahead.
#[cfg(all(target_os = "linux", not(antt_any_unix)))]
mod os {
    pub const THERE: i32 = libc::MAP_FIXED_NOREPLACE;
    pub const ZEROED: Option<i32> = Some(libc::MADV_DONTNEED);
    pub const AHEAD: Option<i32> = Some(libc::MADV_POPULATE_WRITE);
}

#[cfg(not(all(target_os = "linux", not(antt_any_unix))))]
mod os {
    pub const THERE: i32 = 0;
    pub const ZEROED: Option<i32> = None;
    pub const AHEAD: Option<i32> = None;
}

/// The same in bytes, at the address `at` and nowhere else, unless that is 0.
#[cfg(unix)]
fn map(at: usize, bytes: usize) -> Option<*mut u8> {
    let there = if at == 0 { 0 } else { os::THERE };
    let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE | there;
    let hint = std::ptr::without_provenance_mut(at);
    // SAFETY: a fresh anonymous mapping aliases nothing, and this one replaces none.
    let p = unsafe {
        libc::mmap(
            hint,
            bytes,
            libc::PROT_READ | libc::PROT_WRITE,
            flags,
            -1,
            0,
        )
    };
    if p != libc::MAP_FAILED && at != 0 && p != hint {
        // SAFETY: it was made just now, by a system that took the address for a hint.
        unsafe { libc::munmap(p, bytes) };
        return None;
    }
    (p != libc::MAP_FAILED).then_some(p.cast())
}

#[cfg(windows)]
type Reservation = Region;
#[cfg(unix)]
struct Reservation;

#[cfg(windows)]
fn reserve_region(at: Option<usize>, capacity: usize, committed: usize) -> Option<(*mut u8, Reservation)> {
    let region = Region::reserve(capacity, at)?;
    if !region.commit(0, committed) { return None; }
    let base = region.base();
    Some((base, region))
}
#[cfg(unix)]
fn reserve_region(at: Option<usize>, _capacity: usize, committed: usize) -> Option<(*mut u8, Reservation)> {
    Some((map(at.unwrap_or(0), committed)?, Reservation))
}

#[cfg(windows)]
fn extend_region(owner: &Reservation, _base: *mut u8, offset: usize, bytes: usize) -> bool {
    owner.commit(offset, bytes)
}
#[cfg(unix)]
fn extend_region(_owner: &Reservation, base: *mut u8, offset: usize, bytes: usize) -> bool {
    map(base.addr() + offset, bytes).is_some()
}

fn page() -> usize {
    #[cfg(windows)]
    { antt_vm::page_size() }
    #[cfg(unix)]
    {
        // SAFETY: it reads a number.
        unsafe { libc::sysconf(libc::_SC_PAGESIZE) as usize }
    }
}

/// What threads write, on cache lines of its own.
#[derive(Default)]
#[repr(align(128))]
pub struct Apart<T>(pub T);

/// An array of `u32` that threads extend, each through a [`Chunk`] of its own. A word is written before anyone else
/// learns its place, and not again unless no one else has; but for [`Words::cell`]s, which are atomic from then on.
pub struct Words {
    base: *mut u32,
    /// A power of two, less one. So many words are mapped, as many again, or `LONGEST` if that is less, and 2¹⁴ more.
    mask: AtomicUsize,
    /// to how many it may grow
    most: usize,
    /// low places lie below this
    low: usize,
    /// the first place that no chunk holds, in the low part and above
    next: Apart<[AtomicUsize; 2]>,
    /// the words that were asked for in the low part
    asked: AtomicUsize,
    growing: Mutex<()>,
    owner: Reservation,
}

// SAFETY: chunks are disjoint, a place is handed to others only after its run was written, and cells are atomic.
unsafe impl Sync for Words {}
// SAFETY: it owns its mapping.
unsafe impl Send for Words {}

/// A part of [`Words`] that one thread may write.
#[derive(Default)]
pub struct Chunk {
    /// what was written from here on may be taken back
    mark: usize,
    next: usize,
    end: usize,
}

impl Chunk {
    pub fn room(&self) -> usize {
        self.end - self.next
    }

    pub fn mark(&mut self) {
        self.mark = self.next;
    }

    pub fn take_back(&mut self) {
        self.next = self.mark;
    }

    pub fn since_mark(&self, at: usize) -> bool {
        (self.mark..self.next).contains(&at)
    }
}

/// The longest run.
pub const LONGEST: usize = 1 << 23;
const CHUNK: usize = 1 << 16;
const FEW: usize = 1 << 19;

/// The bytes that are mapped for so many words.
fn mapped(len: usize) -> usize {
    4 * (len + len.min(LONGEST) + (1 << 14))
}

/// A place in [`Words`]. Its readers take `k` modulo 16, so they go at most 15 words past what `get` reaches.
#[derive(Clone, Copy)]
pub struct Near<'a>(*const u32, usize, PhantomData<&'a Words>);

impl<'a> Near<'a> {
    #[inline(always)]
    pub fn word(self, k: usize) -> u32 {
        // SAFETY: `mapped` maps 2¹⁴ words past all that `get` reaches, and the writers' callers see to it that it is not being written.
        unsafe { self.0.add(k % 16).read() }
    }

    #[inline(always)]
    pub fn fetch(self) {
        fetch(self.0);
    }

    /// The `len` words from the k-th on.
    #[inline(always)]
    pub fn run(self, k: usize, len: usize) -> &'a [u32] {
        // SAFETY: the same.
        unsafe { std::slice::from_raw_parts(self.0.add(k % 16), (len % LONGEST) & self.1) }
    }
}

impl Words {
    /// At most `most` words, a power of two. Unless address space is free, they begin as a few, at an address with
    /// much room behind it, and more are mapped there on need.
    pub fn new(most: usize) -> Words {
        Words::begin(most, is_short() && most > FEW)
    }

    fn begin(most: usize, short: bool) -> Words {
        let first = (stack_address() >> 20) * 61;
        #[cfg(unix)]
        let few = |k: usize| {
            let (base, owner) = reserve_region(Some(roomy(first + k)?), mapped(most), mapped(FEW))?;
            Some((FEW, most, base, owner))
        };
        #[cfg(windows)]
        let few = |k: usize| {
            let (base, owner) = reserve_region(Some(roomy(first + k)?), mapped(most), mapped(FEW))?;
            Some((FEW, most, base, owner))
        };
        #[cfg(unix)]
        let fits = |k: u32| {
            let len = most >> k;
            let (base, owner) = reserve_region(None, mapped(len), mapped(len))?;
            Some((len, len, base, owner))
        };
        #[cfg(windows)]
        let fits = |k: u32| {
            let capacity = most >> k;
            let len = capacity.min(FEW);
            let (base, owner) = reserve_region(None, mapped(capacity), mapped(len))?;
            Some((len, capacity, base, owner))
        };
        let (len, most, base, owner) = (short.then(|| (0..2048).find_map(few)).flatten())
            .or_else(|| (2 * u32::from(short)..most.ilog2()).find_map(fits))
            .unwrap_or_else(|| limit(Limit::Memory));
        let low = (len / 4).min(1 << 23);
        Words {
            base: base.cast(),
            mask: AtomicUsize::new(len - 1),
            most,
            low,
            next: Apart([AtomicUsize::new(low), AtomicUsize::new(8)]),
            asked: AtomicUsize::new(0),
            growing: Mutex::default(),
            owner,
        }
    }

    /// Whether the places below `end` are there.
    fn reach(&self, end: usize) -> bool {
        let _alone = self.growing.lock();
        let (len, wider) = (self.mask.load(Relaxed) + 1, end.next_power_of_two());
        if len < wider {
            if wider > self.most || !extend_region(&self.owner, self.base.cast(), mapped(len), mapped(wider) - mapped(len)) {
                return false;
            }
            self.mask.store(wider - 1, Release);
        }
        true
    }

    /// No place has been given from here on.
    #[cfg(test)]
    pub fn top(&self) -> usize {
        self.next.0[0].load(Relaxed)
    }

    /// All places are given that 31 bits can name.
    pub fn ended(&self) -> bool {
        self.next.0[0].load(Relaxed) >= 1 << 31
    }

    pub fn low_taken(&self) -> usize {
        self.asked.load(Relaxed)
    }

    /// Room for `need` words or more; `low`: beside the other lists, while there is room.
    pub fn chunk(&self, low: bool, need: usize) -> Option<Chunk> {
        let size = need.max(if low { 1 << 10 } else { CHUNK });
        let low = low && self.asked.fetch_add(size, Relaxed) + size < self.low / 2;
        // (a request that is refused moves `next` too, which must not wrap at 32 bits)
        if self.next.0[usize::from(low)].load(Relaxed) > self.most {
            return None;
        }
        let next = self.next.0[usize::from(low)].fetch_add(size, Relaxed);
        let end = next + size;
        let there = if low {
            end <= self.low
        } else {
            self.reach(end)
        };
        there.then_some(Chunk {
            mark: next,
            next,
            end,
        })
    }

    /// Gives back the pages of a chunk's free part.
    ///
    /// # Safety
    /// No one reads that part, or holds a borrow of it.
    pub unsafe fn recycle(&self, chunk: &mut Chunk) {
        let at = |place: usize| self.base.addr() + 4 * place;
        give_back(self.base, pages(at(chunk.next), at(chunk.end)));
    }

    /// Writes `head` and `tail`, and gives the place of `head`.
    ///
    /// # Safety
    /// No one reads the chunk's free part, or holds a borrow of it.
    #[inline]
    pub unsafe fn push<const N: usize>(&self, c: &mut Chunk, head: &[u32; N], tail: &[u32]) -> u32 {
        let at = c.next;
        assert!(N + tail.len() <= c.room() && c.end <= self.mask() + 1);
        c.next = at + N + tail.len();
        // SAFETY: at..c.next lies in that part, which is mapped.
        unsafe {
            self.base.add(at).cast::<[u32; N]>().write(*head);
            (tail.iter().zip(at + N..)).for_each(|(&word, k)| self.base.add(k).write(word));
        }
        at as u32
    }

    /// Writes a word again.
    ///
    /// # Safety
    /// No one reads it meanwhile, or holds a borrow of it.
    pub unsafe fn mend(&self, c: &mut Chunk, at: usize, word: u32) {
        assert!(c.since_mark(at));
        // SAFETY: it is mapped, and the rest is the caller's.
        unsafe { self.base.add(at & self.mask()).write(word) }
    }

    /// # Safety
    /// While the borrow lasts, and once others know its place, the word is used in this way alone.
    #[inline(always)]
    pub unsafe fn cell(&self, at: usize) -> &AtomicU32 {
        // SAFETY: it is mapped and aligned, and the rest is the caller's.
        unsafe { AtomicU32::from_ptr(self.base.add(at & self.mask())) }
    }

    #[inline(always)]
    fn mask(&self) -> usize {
        self.mask.load(Relaxed)
    }

    /// The `len` words from place `at` on.
    #[inline(always)]
    pub fn get(&self, at: usize, len: usize) -> &[u32] {
        let mask = self.mask();
        // SAFETY: every such range is mapped, and the writers' callers see to it that it is not written meanwhile.
        unsafe { std::slice::from_raw_parts(self.base.add(at & mask), (len % LONGEST) & mask) }
    }

    #[inline(always)]
    pub fn near(&self, at: usize) -> Near<'_> {
        let mask = self.mask();
        Near(self.base.wrapping_add(at & mask), mask, PhantomData)
    }

    #[inline(always)]
    pub fn word(&self, at: usize) -> u32 {
        // SAFETY: as above.
        unsafe { self.base.add(at & self.mask()).read() }
    }
}

/// For the tests, in which Miri judges each call.
#[cfg(test)]
impl Words {
    fn pushed<const N: usize>(&self, c: &mut Chunk, head: &[u32; N], tail: &[u32]) -> u32 {
        // SAFETY: the test's.
        unsafe { self.push(c, head, tail) }
    }

    fn mended(&self, c: &mut Chunk, at: usize, word: u32) {
        // SAFETY: the same.
        unsafe { self.mend(c, at, word) }
    }

    fn recycled(&self, c: &mut Chunk) {
        // SAFETY: the same.
        unsafe { self.recycle(c) }
    }

    fn link(&self, at: usize) -> &AtomicU32 {
        // SAFETY: the same.
        unsafe { self.cell(at) }
    }
}

impl Drop for Words {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            // SAFETY: the mapping is this value's own, and no borrow of it is left.
            unsafe { libc::munmap(self.base.cast(), mapped(self.mask() + 1)) };
        }
    }
}

/// So many words of a room, and of what is mapped past its end, that no `u16` lies outside.
pub type Window = [Cell<u64>; 1 << 16];

/// Words for one thread at a time, zero at first; a power of two of them.
pub struct Cells(*mut Cell<u64>, usize, Reservation, AtomicUsize);

// SAFETY: it owns its mapping, and a `Room` cannot leave the thread that borrows it.
unsafe impl Send for Cells {}

/// A borrow of them, in which a place is cut to their number.
#[derive(Clone, Copy)]
pub struct Room<'h> {
    base: *const Cell<u64>,
    /// their number, less one
    mask: usize,
    cells: &'h Cells,
    of: PhantomData<&'h Cell<u64>>,
}

impl Cells {
    /// None: the address space is not to be had.
    pub fn new(len: usize) -> Option<Cells> {
        assert!(len.is_power_of_two());
        let bytes = (len + size_of::<Window>() / 8).checked_mul(8)?;
        #[cfg(windows)]
        {
            let owner = Region::reserve(bytes, None)?;
            let initial = bytes.min(1 << 20);
            if !owner.commit(0, initial) { return None; }
            let base = owner.base();
            Some(Cells(base.cast(), len, owner, AtomicUsize::new(0)))
        }
        #[cfg(unix)]
        {
            reserve_region(None, bytes, bytes)
                .map(|(base, owner)| Cells(base.cast(), len, owner, AtomicUsize::new(usize::MAX)))
        }
    }

    pub fn room(&self) -> Room<'_> {
        Room {
            base: self.0,
            mask: self.1 - 1,
            cells: self,
            of: PhantomData,
        }
    }

    // Commit the pages intersecting a cell range before exposing references to them.
    fn ensure(&self, first: usize, count: usize) {
        #[cfg(windows)]
        {
            if count == 0 { return; }
            let page = page();
            let Some(byte_first) = first.checked_mul(8) else { panic!("cell offset overflow"); };
            let Some(byte_last) = first.checked_add(count).and_then(|n| n.checked_mul(8)) else {
                panic!("cell range overflow");
            };
            let from = byte_first / page * page;
            let to = byte_last.div_ceil(page) * page;
            let total = (self.1 + size_of::<Window>() / 8) * 8;
            assert!(to <= total, "cell range exceeds the reservation");
            if count == 1 {
                let cached = self.3.load(Relaxed);
                if cached == from { return; }
            }
            let ok = unsafe {
                antt_vm::commit_at(self.0.cast::<u8>().add(from), to - from)
            };
            assert!(ok, "VirtualAlloc(MEM_COMMIT) failed for cell range");
            if count == 1 { self.3.store(from, Relaxed); }
        }
        #[cfg(unix)]
        { let _ = (first, count); }
    }
}

impl<'h> Room<'h> {
    #[inline(always)]
    pub fn at(self, place: usize) -> &'h Cell<u64> {
        let place = place & self.mask;
        self.cells.ensure(place, 1);
        // SAFETY: this single cell's page is committed by ensure(), and the
        // owning reservation outlives the returned borrow.
        unsafe { &*self.base.add(place) }
    }

    /// Number of reserved cells. This does not form a slice over uncommitted pages.
    #[inline(always)]
    pub fn len(self) -> usize {
        self.mask + 1
    }

    /// A slice of a range that the caller has already committed.
    pub fn slice(self, first: usize, count: usize) -> &'h [Cell<u64>] {
        let len = self.mask + 1;
        assert!(first <= len && count <= len - first, "cell range exceeds the reservation");
        // SAFETY: the caller guarantees this exact range is committed.
        unsafe { std::slice::from_raw_parts(self.base.add(first), count) }
    }

    /// A committed slice of this room, without forming a slice over reserved pages.
    pub fn range(self, first: usize, count: usize) -> &'h [Cell<u64>] {
        let len = self.mask + 1;
        assert!(first <= len && count <= len - first, "cell range exceeds the reservation");
        self.cells.ensure(first, count);
        self.slice(first, count)
    }

    pub fn all(self) -> &'h [Cell<u64>] {
        // SAFETY: callers must ensure the returned range is committed before creating this slice.
        unsafe { std::slice::from_raw_parts(self.base, self.mask + 1) }
    }

    #[inline(always)]
    fn window(self, place: usize) -> &'h Window {
        let place = place & self.mask;
        // SAFETY: the mapping lives as long as the borrow, and a window more is reserved.
        unsafe { &*self.base.add(place).cast() }
    }

    // Ensures the prefix a table iterates directly through all().
    pub fn ensure(self, first: usize, count: usize) {
        self.cells.ensure(first, count);
    }

    /// From a place that needs no cutting, unless the caller is wrong.
    #[inline(always)]
    pub fn from(self, place: usize) -> &'h Window {
        assert!(place <= self.mask);
        self.cells.ensure(place, size_of::<Window>() / 8);
        self.window(place)
    }

    /// Where the window begins.
    #[inline(always)]
    pub fn place(self, it: &Window) -> usize {
        it.as_ptr().addr().wrapping_sub(self.base.addr()) / 8
    }
}

/// The whole pages between two addresses.
fn pages(from: usize, to: usize) -> Range<usize> {
    let page = page();
    from.next_multiple_of(page).min(to)..(to / page * page).max(from.next_multiple_of(page).min(to))
}

/// Whether they were given back, of the memory to which `among` points. On Linux they then read as zero; elsewhere
/// only if they were zero before.
fn give_back<T>(among: *const T, pages: Range<usize>) -> bool {
    let from = among.with_addr(pages.start).cast_mut().cast::<u8>();
    #[cfg(windows)]
    {
        if !pages.is_empty() {
            // Keep the range committed because judge Words may reuse it without a recommit.
            // SAFETY: each caller gives back an exclusively owned, page-aligned range.
            unsafe { from.write_bytes(0, pages.len()) };
        }
        true
    }
    #[cfg(unix)]
    {
        let how = os::ZEROED.unwrap_or(libc::MADV_FREE);
        // SAFETY: each caller names memory that it alone holds and may set to zero.
        pages.is_empty() || unsafe { libc::madvise(from.cast(), pages.len(), how) } == 0
    }
}

/// Asks for the pages at once, which are about to be written. (An older system refuses, and nothing is lost.)
pub fn commit(words: &[Cell<u64>]) {
    let all = words.as_ptr_range();
    #[cfg(windows)]
    {
        // Windows reservations are PAGE_NOACCESS until committed. Unlike madvise,
        // VirtualAlloc(MEM_COMMIT) must cover every page touched by the write:
        // round the range outward, not inward as pages() does for release.
        if !words.is_empty() {
            let page = page();
            let from_at = all.start.addr() / page * page;
            let to_at = all.end.addr().div_ceil(page) * page;
            let from = all.start.with_addr(from_at).cast_mut().cast::<u8>();
            if !antt_vm::commit_at(from, to_at - from_at) {
                limit(Limit::Memory);
            }
        }
    }
    #[cfg(unix)]
    {
        let whole = pages(all.start.addr(), all.end.addr());
        let from: *mut u8 = all.start.with_addr(whole.start).cast_mut().cast();
        if let Some(how) = os::AHEAD {
            // SAFETY: it changes no content.
            unsafe { libc::madvise(from, whole.len(), how) };
        }
    }
}

/// Sets the words to zero, and gives their whole pages back.
pub fn release(words: &[Cell<u64>]) {
    let all = words.as_ptr_range();
    let whole = pages(all.start.addr(), all.end.addr());
    let [from, to] = [whole.start, whole.end].map(|at| (at - all.start.addr()) / 8);
    if os::ZEROED.is_none() {
        words[from..to].iter().for_each(|w| w.set(0));
    }
    let gone = if give_back(all.start, whole) {
        to
    } else {
        from
    };
    words[..from]
        .iter()
        .chain(&words[gone..])
        .for_each(|w| w.set(0));
}

impl Drop for Cells {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            // SAFETY: the mapping is this value's own, and no borrow of it is left.
            unsafe { libc::munmap(self.0.cast(), self.1 * 8 + size_of::<Window>()) };
        }
        let _ = &self.2;
    }
}

/// A zeroed table whose pages are committed as they are touched.
pub struct Table<T>(*mut T, usize, Reservation);

// SAFETY: it holds atomics.
unsafe impl<T: Atomic> Sync for Table<T> {}
// SAFETY: it owns its mapping.
unsafe impl<T: Atomic> Send for Table<T> {}

/// # Safety
/// All zeros is a value of the type, which threads may share.
pub unsafe trait Atomic {}
// SAFETY: it is so.
unsafe impl Atomic for AtomicU64 {}

pub fn zeroed<T: Atomic>(len: usize) -> Option<Table<T>> {
    let bytes = len.checked_mul(size_of::<T>())?;
    reserve_region(None, bytes, bytes).map(|(base, owner)| Table(base.cast(), len, owner))
}

impl<T: Atomic> std::ops::Deref for Table<T> {
    type Target = [T];
    #[inline(always)]
    fn deref(&self) -> &[T] {
        // SAFETY: the mapping lives as long as `self`, and all zeros is such a value.
        unsafe { std::slice::from_raw_parts(self.0, self.1) }
    }
}

impl<T> Drop for Table<T> {
    fn drop(&mut self) {
        let _ = &self.2;
        #[cfg(unix)]
        {
            // SAFETY: the mapping is this value's own, and no borrow of it is left.
            unsafe { libc::munmap(self.0.cast(), self.1 * size_of::<T>()) };
        }
    }
}

#[inline(always)]
pub fn prefetch<T>(it: &T) {
    fetch(std::ptr::from_ref(it));
}

#[inline(always)]
fn fetch<T>(_at: *const T) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: a hint, which reads nothing.
    unsafe {
        use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
        _mm_prefetch::<_MM_HINT_T0>(_at.cast())
    }
}

/// Words read as a type that is one word.
///
/// # Safety
/// The type is `repr(transparent)` over `u32`.
pub unsafe trait Word: Copy {}
// SAFETY: `ids!` makes it so.
unsafe impl Word for crate::term::Tm {}
// SAFETY: the same.
unsafe impl Word for crate::term::Name {}
// SAFETY: the same.
unsafe impl Word for crate::term::Level {}

#[inline(always)]
pub fn words_as<T: Word>(w: &[u32]) -> &[T] {
    // SAFETY: the layouts are the same.
    unsafe { std::slice::from_raw_parts(w.as_ptr().cast(), w.len()) }
}

#[inline(always)]
pub fn as_words<T: Word>(w: &[T]) -> &[u32] {
    // SAFETY: the layouts are the same.
    unsafe { std::slice::from_raw_parts(w.as_ptr().cast(), w.len()) }
}

/// A machine, kept together with what it borrows, which is dropped after it.
pub struct Tied(
    Box<Machine<'static>>,
    #[expect(dead_code)] Box<Memory>,
    Arc<Globals>,
    /// the words of its heap
    usize,
);

// SAFETY: the machine and the memory, which it alone borrows, move together; the tables are `Sync`.
unsafe impl Send for Tied {}

impl Tied {
    /// With a heap of so many words. None: the address space is not to be had, or the session's machines would take
    /// more than half of it. For a heap past 2³² words it counts as 128 TiB at most, which is what systems give.
    pub fn new(g: Arc<Globals>, words: usize) -> Option<Tied> {
        let bits = if words as u64 > 1 << 32 { 47 } else { 63 };
        let space = (address_space() as u64).min(1 << bits);
        let fits = |all: usize| words <= 1 << 20 || (all + words) as u64 <= space / 2 / 14;
        (g.rooms
            .try_update(Relaxed, Relaxed, |all| fits(all).then_some(all + words)))
        .ok()?;
        let Some(memory) = Memory::new(words).map(Box::new) else {
            g.rooms.fetch_sub(words, Relaxed);
            return None;
        };
        // SAFETY: neither moves, both outlive the machine, and no borrow of them leaves `with`.
        let machine = unsafe { Machine::new(&*Arc::as_ptr(&g), &*std::ptr::from_ref(&*memory)) };
        Some(Tied(Box::new(machine), memory, g, words))
    }

    /// Another over the same tables, which takes this one's room among the terms.
    pub fn another(&mut self, words: usize) -> Option<Tied> {
        let mut other = Tied::new(self.2.clone(), words)?;
        std::mem::swap(&mut other.0.pen, &mut self.0.pen);
        Some(other)
    }

    pub fn with<R>(&mut self, f: impl for<'a> FnOnce(&mut Machine<'a>) -> R) -> R {
        f(&mut self.0)
    }

    pub fn meter(&mut self) -> &mut Meter {
        &mut self.0.meter
    }
}

impl Drop for Tied {
    fn drop(&mut self) {
        self.2.rooms.fetch_sub(self.3, Relaxed);
    }
}
