//! Runtime model-table slot swap (`BBC_MOD_SWAP`), off unless configured.
//!
//! Remaps the primary character hash in the runtime model hash map to a target
//! model's slot and copies the primary hash into the target archetype's name
//! field so scripts querying the active player model continue to match.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

const LOOKUP_RVA: usize = 0x000b_f819;
const LOOKUP_BYTES: [u8; 34] = [
    0x44, 0x8b, 0x15, 0xb4, 0x64, 0x61, 0x07,
    0x4d, 0x85, 0xd2,
    0x74, 0x3f,
    0x49, 0x89, 0xd1,
    0x48, 0x89, 0xc8,
    0x31, 0xd2,
    0x49, 0xf7, 0xf2,
    0x4c, 0x8d, 0x15, 0x99, 0x64, 0x61, 0x07,
    0x48, 0x6b, 0xd2, 0x58,
];

const SLOT_RVA: usize = 0x04e9_29de;
const SLOT_BYTES: [u8; 31] = [
    0x48, 0x8b, 0x05, 0xdb, 0x32, 0x84, 0x02,
    0x89, 0xca,
    0x41, 0x89, 0xc9,
    0xc1, 0xea, 0x03,
    0x41, 0x83, 0xe1, 0x07,
    0x44, 0x0f, 0xb6, 0x04, 0x10,
    0x48, 0x8b, 0x05, 0x9b, 0x32, 0x84, 0x02,
];

const BUCKET_COUNT_RVA: usize = 0x076d_5cd4;
const BUCKETS_RVA: usize = 0x076d_5cd8;
const BUCKET_SIZE: usize = 0x58;
const LOADED_BITS_RVA: usize = 0x076d_5cc0;
const ARCHETYPES_RVA: usize = 0x076d_5c98;
const ARCHETYPE_STRIDE_RVA: usize = 0x076d_5ca0;
const ARCHETYPE_NAME_OFF: usize = 0x60;
const SLOT_MASK: u32 = 0x3f_ffff;

const PRIMARY_MODEL_HASH: u64 = 0x6b13_b6b4_3f95_9856;
const PRESET_A_HASH: u64 = 0x9546_0bfd_b390_7738;
const PRESET_B_HASH: u64 = 0x6307_3d1e_e4a0_783a;

/// Installs the model-swap watcher for the mapped image at `base`.
/// Call before the executable entry point starts.
pub fn install(base: usize) {
    let dump = std::env::var("BBC_MOD_DUMP_MODELS").is_ok_and(|v| v.trim() == "1");
    let choice = std::env::var("BBC_MOD_SWAP").unwrap_or_default();
    let swap = parse_swap(&choice);

    if swap.is_none() && !dump {
        return;
    }

    // SAFETY: both instruction ranges lie inside the mapped image code section.
    let matches = unsafe {
        std::slice::from_raw_parts((base + LOOKUP_RVA) as *const u8, LOOKUP_BYTES.len()) == LOOKUP_BYTES
            && std::slice::from_raw_parts((base + SLOT_RVA) as *const u8, SLOT_BYTES.len()) == SLOT_BYTES
    };
    if !matches {
        tracing::warn!("wardrobe: model-table code bytes mismatch (different build?): model swap off");
        return;
    }

    if dump {
        tracing::info!("wardrobe: model table dump enabled (BBC_MOD_DUMP_MODELS=1)");
        if let Err(e) = std::thread::Builder::new()
            .name("wardrobe-models".into())
            .spawn(move || dump_loop(base))
        {
            tracing::warn!("wardrobe: model dump thread failed to start: {e}");
        }
    }

    let Some((label, target_hash)) = swap else {
        return;
    };
    tracing::info!("wardrobe: model swap enabled: {label} ({target_hash:#018x})");
    if let Err(e) = std::thread::Builder::new()
        .name("wardrobe-swap".into())
        .spawn(move || swap_loop(base, label, target_hash))
    {
        tracing::warn!("wardrobe: model swap thread failed to start: {e}");
    }
}

fn parse_swap(raw: &str) -> Option<(&'static str, u64)> {
    let s = raw.trim();
    match s.to_ascii_lowercase().as_str() {
        "" | "0" | "off" => None,
        "preset-a" | "preset_a" | "a" => Some(("preset-a", PRESET_A_HASH)),
        "preset-b" | "preset_b" | "b" => Some(("preset-b", PRESET_B_HASH)),
        other => {
            if let Some(hex) = other.strip_prefix("0x") {
                if let Ok(hash) = u64::from_str_radix(hex, 16) {
                    return Some(("custom", hash));
                }
            }
            tracing::warn!("wardrobe: invalid BBC_MOD_SWAP={s} (expected preset-a, preset-b, or 0x<u64>)");
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Entry {
    value: *mut u32,
    keys: usize,
    values: usize,
    count: u32,
    buckets: u32,
}

unsafe fn read_volatile<T: Copy>(at: usize) -> T {
    // SAFETY: caller ensures `at` points to readable mapped memory.
    unsafe { std::ptr::read_volatile(at as *const T) }
}

unsafe fn find(base: usize, hash: u64) -> Option<Entry> {
    unsafe {
        let buckets: u32 = read_volatile(base + BUCKET_COUNT_RVA);
        if buckets == 0 {
            return None;
        }
        let bucket = base + BUCKETS_RVA + (hash % u64::from(buckets)) as usize * BUCKET_SIZE;
        let count: u32 = read_volatile(bucket + 4);
        let keys: usize = read_volatile(bucket + 8);
        let values: usize = read_volatile(bucket + 0x18);
        if keys == 0 || values == 0 || count > 1 << 20 {
            return None;
        }
        (0..count as usize)
            .find(|&i| read_volatile::<u64>(keys + i * 8) == hash)
            .map(|i| Entry {
                value: (values + i * 4) as *mut u32,
                keys,
                values,
                count,
                buckets,
            })
    }
}

unsafe fn archetype(base: usize, value: u32) -> Option<usize> {
    let slot = value & SLOT_MASK;
    if slot == SLOT_MASK {
        return None;
    }
    unsafe {
        let bits: usize = read_volatile(base + LOADED_BITS_RVA);
        let array: usize = read_volatile(base + ARCHETYPES_RVA);
        if bits == 0 || array == 0 {
            return None;
        }
        if (read_volatile::<u8>(bits + (slot >> 3) as usize) >> (slot & 7)) & 1 == 0 {
            return None;
        }
        let stride: u32 = read_volatile(base + ARCHETYPE_STRIDE_RVA);
        let at: usize = read_volatile(array + slot as usize * stride as usize);
        (at != 0).then_some(at)
    }
}

fn swap_loop(base: usize, label: &'static str, target_hash: u64) {
    let mut last: Option<(Entry, Entry, u32)> = None;
    let mut verified_name_field = false;
    let mut swaps = 0u32;

    loop {
        std::thread::sleep(Duration::from_millis(250));
        let now = unsafe {
            let (Some(primary), Some(other)) = (find(base, PRIMARY_MODEL_HASH), find(base, target_hash)) else {
                last = None;
                continue;
            };
            (primary, other, read_volatile::<u32>(other.value as usize))
        };
        let (primary, _, other_value) = now;
        if last != Some(now) {
            last = Some(now);
            continue;
        }

        unsafe {
            let primary_value: u32 = read_volatile(primary.value as usize);
            if primary_value == other_value {
                continue;
            }
            let Some(other_arch) = archetype(base, other_value) else {
                continue;
            };
            if !verified_name_field {
                let Some(own_arch) = archetype(base, primary_value) else {
                    continue;
                };
                let existing_name: u64 = read_volatile(own_arch + ARCHETYPE_NAME_OFF);
                if existing_name != PRIMARY_MODEL_HASH {
                    tracing::warn!(
                        "wardrobe: primary archetype +{ARCHETYPE_NAME_OFF:#x} is {existing_name:#018x}, \
                         skipping name copy"
                    );
                } else {
                    verified_name_field = true;
                }
            }
            if verified_name_field {
                std::ptr::write_volatile((other_arch + ARCHETYPE_NAME_OFF) as *mut u64, PRIMARY_MODEL_HASH);
            }
            std::ptr::write_volatile(primary.value, other_value);
            swaps += 1;
            tracing::info!(
                "wardrobe: swapped primary -> {label}: slot {:#x} (was {:#x}), buckets={}, count={swaps}",
                other_value & SLOT_MASK,
                primary_value & SLOT_MASK,
                primary.buckets
            );
        }
    }
}

unsafe fn all_models(base: usize) -> Option<Vec<(u64, u32)>> {
    unsafe {
        let buckets: u32 = read_volatile(base + BUCKET_COUNT_RVA);
        if buckets == 0 || buckets > 1 << 24 {
            return None;
        }
        let mut out = Vec::new();
        for b in 0..buckets as usize {
            let bucket = base + BUCKETS_RVA + b * BUCKET_SIZE;
            let count: u32 = read_volatile(bucket + 4);
            let keys: usize = read_volatile(bucket + 8);
            let values: usize = read_volatile(bucket + 0x18);
            if count == 0 || keys == 0 || values == 0 || count > 1 << 20 {
                continue;
            }
            for i in 0..count as usize {
                out.push((read_volatile::<u64>(keys + i * 8), read_volatile::<u32>(values + i * 4)));
            }
        }
        Some(out)
    }
}

fn dump_loop(base: usize) {
    let mut last_len = 0usize;
    let mut stable = 0u32;
    let mut written = false;
    let mut by_slot: HashMap<u32, Vec<u64>> = HashMap::new();
    let mut loaded: HashSet<u32> = HashSet::new();
    let mut first_scan = true;

    loop {
        std::thread::sleep(Duration::from_secs(1));
        let Some(all) = (unsafe { all_models(base) }) else {
            continue;
        };
        if all.len() != last_len {
            last_len = all.len();
            stable = 0;
            by_slot.clear();
            for &(hash, value) in &all {
                by_slot.entry(value & SLOT_MASK).or_default().push(hash);
            }
            continue;
        }
        stable += 1;
        if stable >= 3 && !written && !all.is_empty() {
            let mut text = String::new();
            for (hash, value) in &all {
                text.push_str(&format!("{hash:#018x} {:#x} {value:#010x}\n", value & SLOT_MASK));
            }
            match std::fs::write("model-table.txt", text) {
                Ok(()) => tracing::info!("wardrobe: wrote {} entries to model-table.txt", all.len()),
                Err(e) => tracing::warn!("wardrobe: failed to write model-table.txt: {e}"),
            }
            written = true;
        }
        let max_slot = by_slot.keys().copied().filter(|&s| s != SLOT_MASK).max().unwrap_or(0);
        let now: HashSet<u32> = unsafe {
            let bits: usize = read_volatile(base + LOADED_BITS_RVA);
            if bits == 0 {
                continue;
            }
            (0..=max_slot)
                .filter(|&s| ((read_volatile::<u8>(bits + (s >> 3) as usize) >> (s & 7)) & 1) == 1)
                .collect()
        };
        if !first_scan {
            for slot in now.difference(&loaded) {
                let names: Vec<String> = by_slot
                    .get(slot)
                    .map_or_else(Vec::new, |v| v.iter().map(|h| format!("{h:#018x}")).collect());
                tracing::info!("wardrobe: slot loaded {slot:#x}: {}", names.join(","));
            }
        } else {
            first_scan = false;
        }
        loaded = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_swap_presets_and_hex() {
        assert_eq!(parse_swap(""), None);
        assert_eq!(parse_swap("off"), None);
        assert_eq!(parse_swap("preset-a"), Some(("preset-a", PRESET_A_HASH)));
        assert_eq!(parse_swap("preset-b"), Some(("preset-b", PRESET_B_HASH)));
        assert_eq!(parse_swap("0x123456789abcdef0"), Some(("custom", 0x1234_5678_9abc_def0)));
        assert_eq!(parse_swap("invalid"), None);
    }
}
