//! Bytes of the title's image changed at load, before any of its code runs:
//! `VICTORY_TITLE_PATCH=<offset>=<bytes there>:<new bytes>[,...]` (the offset
//! in the image, decimal or `0x` hexadecimal; the bytes in hexadecimal, as
//! many new ones as there are old). Off without it. A place whose bytes are
//! not the ones named (another build of the title) is left as it is, as is
//! one past the image.
//!
//! For a constant of the title's that does not suit the host. The case it was
//! made for: a title whose shader-visible view heap is larger than a host's
//! heap may be (NVIDIA: 1,000,000 views), where the slots past the host's read
//! null. Its heap ends in a pool of blocks of views it hands out afresh every
//! frame, so the views a frame uses lie anywhere in it. Fewer blocks make
//! the heap fit; the number of blocks is a constant in its code
//! (`docs/findings.md`).

/// What `VICTORY_TITLE_PATCH` asks: (offset, old bytes, new bytes).
fn asked(list: &str) -> Vec<(usize, Vec<u8>, Vec<u8>)> {
    let number = |s: &str| -> Option<usize> {
        let s = s.trim();
        match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
            Some(hex) => usize::from_str_radix(hex, 16).ok(),
            None => s.parse().ok(),
        }
    };
    let bytes = |s: &str| -> Option<Vec<u8>> {
        let s = s.trim();
        if s.is_empty() || !s.len().is_multiple_of(2) {
            return None;
        }
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
    };
    list.split(',')
        .filter(|p| !p.trim().is_empty())
        .filter_map(|p| {
            let (at, change) = p.split_once('=')?;
            let (old, new) = change.split_once(':')?;
            let (old, new) = (bytes(old)?, bytes(new)?);
            (old.len() == new.len()).then_some((number(at)?, old, new))
        })
        .collect()
}

/// Makes the changes `VICTORY_TITLE_PATCH` asks for in the image at `base` of
/// `size` bytes.
///
/// # Safety
/// The image at `base` is mapped, `size` bytes, and none of its code has run.
pub unsafe fn apply_asked(base: usize, size: usize) {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let Ok(list) = std::env::var("VICTORY_TITLE_PATCH") else {
        return;
    };
    for (at, old, new) in asked(&list) {
        if at.checked_add(old.len()).is_none_or(|end| end > size) {
            tracing::warn!(at, "VICTORY_TITLE_PATCH: not in the image, left");
            continue;
        }
        let place = (base + at) as *mut u8;
        // SAFETY: inside the mapped image (checked above).
        let now = unsafe { std::slice::from_raw_parts(place, old.len()) };
        if now != old.as_slice() {
            tracing::warn!(at = format_args!("{at:#x}"), now = ?now, "VICTORY_TITLE_PATCH: other bytes there, left");
            continue;
        }
        let mut was = 0;
        // SAFETY: the image's bytes checked above; their protection is put
        // back after, and none of the title's code runs yet.
        unsafe {
            if VirtualProtect(place as *const _, new.len(), PAGE_EXECUTE_READWRITE, &mut was) == 0 {
                tracing::warn!(at, "VICTORY_TITLE_PATCH: cannot be written");
                continue;
            }
            std::ptr::copy_nonoverlapping(new.as_ptr(), place, new.len());
            VirtualProtect(place as *const _, new.len(), was, &mut was);
            FlushInstructionCache(GetCurrentProcess(), place as *const _, new.len());
        }
        tracing::info!(at = format_args!("{at:#x}"), new = ?new, "VICTORY_TITLE_PATCH: bytes of the title's changed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_asked() {
        assert_eq!(asked("0x43a4864=d8:5c"), vec![(0x43a4864, vec![0xd8], vec![0x5c])]);
        assert_eq!(asked(" 16 = 0102:0304 ,"), vec![(16, vec![1, 2], vec![3, 4])]);
        // Lengths that differ, odd digits, no new bytes, no offset.
        assert_eq!(asked("8=0102:03,8=012:345,8=01,x=01:02"), vec![]);
    }
}
