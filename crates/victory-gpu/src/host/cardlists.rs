//! Diagnostics: how long the card works on each of the title's lists, by
//! its own timestamps (`VICTORY_CARD_LISTS=1`). A list of nothing but a
//! timestamp goes ahead of a submission's lists and one behind each of
//! them; a list's time is from the stamp before it to its own. Lists are
//! named by the pipelines they bind, and the frame-rate line says which
//! names took the card's time.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

use super::Host;

/// Stamps written before the first ones are read and used again: some
/// fifty frames of 150 lists.
const SLOTS: usize = 8192;

/// What a stamp ends: the list it is behind, and the slot of the stamp
/// before that list. None: the first stamp of a submission.
type Ends = Option<(Arc<str>, usize)>;

struct CardLists {
    _allocator: ID3D12CommandAllocator,
    _heap: ID3D12QueryHeap,
    _back: ID3D12Resource,
    /// The mapped results, a tick count a slot.
    data: usize,
    lists: Vec<ID3D12CommandList>,
    /// What each slot's stamp ends, and its value when the slot was taken
    /// again (the stamp before a list is read just before its own).
    ends: Vec<Ends>,
    read: Vec<u64>,
    ticks_per_ms: f64,
    next: usize,
    /// The slot of the last stamp given in this submission.
    last: usize,
    /// Ticks by name since the last line, and how many lists.
    sums: HashMap<Arc<str>, (u64, u64)>,
}

// SAFETY: free-threaded objects and a mapping only read behind a lock.
unsafe impl Send for CardLists {}

pub(super) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_LISTS").is_some_and(|v| v == "1"))
}

static MADE: Mutex<Option<Option<CardLists>>> = Mutex::new(None);

impl CardLists {
    /// The next slot's list, ending `ends`; what that slot held before is
    /// read and added up.
    fn take(&mut self, ends: Ends) -> ID3D12CommandList {
        let i = self.next;
        self.next = (i + 1) % SLOTS;
        // SAFETY: inside the mapping; written by the card at whole words,
        // that many stamps ago: long done.
        let now = unsafe {
            let at = (self.data as *mut u64).add(i);
            let v = at.read_volatile();
            at.write_volatile(0);
            v
        };
        self.read[i] = now;
        if let Some((name, before)) = self.ends[i].take() {
            let start = self.read[before];
            if start != 0 && now >= start {
                let sum = self.sums.entry(name).or_default();
                sum.0 += now - start;
                sum.1 += 1;
            }
        }
        self.ends[i] = ends;
        self.last = i;
        self.lists[i].clone()
    }
}

impl Host {
    fn card_lists<R>(&self, f: impl FnOnce(&mut CardLists) -> R) -> Option<R> {
        if !on() {
            return None;
        }
        let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
        let lists = made
            .get_or_insert_with(|| {
                self.make_card_lists()
                    .inspect_err(|e| tracing::warn!(error = %e, "no stamps between lists"))
                    .ok()
            })
            .as_mut()?;
        Some(f(lists))
    }

    /// The stamp that goes ahead of a submission's lists.
    pub(super) fn card_list_front(&self) -> Option<ID3D12CommandList> {
        self.card_lists(|c| c.take(None))
    }

    /// The stamp that goes behind a list named `name`, after the one before.
    pub(super) fn card_list_behind(&self, name: &str) -> Option<ID3D12CommandList> {
        self.card_lists(|c| {
            let before = c.last;
            c.take(Some((Arc::from(name), before)))
        })
    }

    fn make_card_lists(&self) -> windows::core::Result<CardLists> {
        let device = &self.device;
        // SAFETY: plain object creation; lists of one allocator recorded one
        // after the other.
        unsafe {
            let mut heap: Option<ID3D12QueryHeap> = None;
            device.CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: SLOTS as u32, NodeMask: 0 },
                &mut heap,
            )?;
            let heap = heap.ok_or_else(windows::core::Error::empty)?;
            let back = self.read_back_buffer(8 * SLOTS as u64).ok_or_else(windows::core::Error::empty)?;
            let mut data = std::ptr::null_mut();
            back.Map(0, None, Some(&mut data))?;
            std::ptr::write_bytes(data.cast::<u8>(), 0, 8 * SLOTS);
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let mut lists = Vec::with_capacity(SLOTS);
            for i in 0..SLOTS as u32 {
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                list.EndQuery(&heap, D3D12_QUERY_TYPE_TIMESTAMP, i);
                list.ResolveQueryData(&heap, D3D12_QUERY_TYPE_TIMESTAMP, i, 1, &back, u64::from(i) * 8);
                list.Close()?;
                lists.push(list.cast()?);
            }
            Ok(CardLists {
                _allocator: allocator,
                _heap: heap,
                _back: back,
                data: data as usize,
                lists,
                ends: vec![None; SLOTS],
                read: vec![0; SLOTS],
                ticks_per_ms: self.queue.GetTimestampFrequency()? as f64 / 1000.0,
                next: 0,
                last: 0,
                sums: HashMap::new(),
            })
        }
    }
}

/// A list's name: the pipelines it binds, the first few.
pub(super) fn name(pipelines: &std::collections::BTreeSet<String>) -> String {
    if pipelines.is_empty() {
        return "(no pipeline)".to_owned();
    }
    let mut text = format!("{} pipelines: ", pipelines.len());
    for (i, p) in pipelines.iter().take(4).enumerate() {
        if i > 0 {
            text.push_str(", ");
        }
        text.extend(p.chars().take(60));
    }
    text
}

/// For the frame-rate line: the names that took the card's time, per frame
/// (of some fifty frames ago).
pub(super) fn line(frames: f64) {
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(c)) = made.as_mut() else {
        return;
    };
    let sums = std::mem::take(&mut c.sums);
    let ms = |ticks: u64| ticks as f64 / c.ticks_per_ms / frames;
    let total: u64 = sums.values().map(|s| s.0).sum();
    let mut by: Vec<(Arc<str>, (u64, u64))> = sums.into_iter().collect();
    by.sort_by_key(|a| std::cmp::Reverse(a.1.0));
    let mut text = String::new();
    for (name, (ticks, n)) in by.iter().take(30) {
        text.push_str(&format!("\n  {:6.2} ms {:5.1} lists  {name}", ms(*ticks), *n as f64 / frames));
    }
    tracing::info!("the card's time by list per frame: {:.1} ms in {} names{text}", ms(total), by.len());
}
