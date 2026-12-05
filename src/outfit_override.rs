//! Runtime outfit streaming and atomic single-request outfit override
//! (`BBC_MOD_OUTFIT`), off unless configured.
//!
//! When active, hooks the runtime script mutex to:
//! 1. Request streaming for the target outfit key if its variation set is not
//!    yet loaded in store 0.
//! 2. Once loaded and no matching request is already in flight, allocate one
//!    variation request, attach with mode 0, remove conflicting worn entries,
//!    add `{target_outfit, 0}`, and commit atomically with completion/release
//!    callbacks.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const LOCK_RVA: usize = 0x0000_4b40;
const LOCK_ENTRY: [u8; 12] = [
    0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53,
    0x48, 0x83, 0xec, 0x28,
];
const UNLOCK_RVA: usize = 0x04d9_dab0;
const MODEL_BY_HASH_RVA: usize = 0x000b_f810;
const STREAM_REQ_RVA: usize = 0x007a_0f90;
const ALLOC_REQ_RVA: usize = 0x01ad_8d40;
const PREPARE_REQ_RVA: usize = 0x01aa_b2b0;
const ATTACH_RVA: usize = 0x01ad_8e10;
const ATTACH_ENTRY: [u8; 19] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53,
    0x48, 0x81, 0xec, 0x78, 0x01, 0x00, 0x00,
];
const ADD_RVA: usize = 0x01d8_e120;
const ADD_ENTRY: [u8; 16] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53,
    0x48, 0x83, 0xec, 0x28,
];
const REMOVE_RVA: usize = 0x0277_7040;
const COMMIT_RVA: usize = 0x0279_93d0;
const RELEASE_RVA: usize = 0x01ad_8a70;
const STORE_FIND_RVA: usize = 0x03e4_79a0;
const VAR_OBJ_RVA: usize = 0x050a_16e0;

const CB_A_INVOKE_RVA: usize = 0x0279_9230;
const CB_A_CLONE_RVA: usize = 0x0236_c450;
const CB_B_INVOKE_RVA: usize = 0x0279_9220;
const CB_B_CLONE_RVA: usize = 0x013b_41f0;
const CB_DESTROY_RVA: usize = 0x0000_4380;

const SCRIPT_LOCK_RVA: usize = 0x0aad_44e0;
const PLAYER_ACTOR_RVA: usize = 0x0ab5_6e38;
const ACTOR_POOL_RVA: usize = 0x0abb_6918;
const STORE_ARRAY_RVA: usize = 0x0ab5_6730;
const OUTFIT_TABLE_RVA: usize = 0x078a_9640;
const REQUEST_LOCK_RVA: usize = 0x0789_5ab8;
const REQUEST_COUNT_RVA: usize = 0x078a_34d4;
const REQUEST_ENTRIES_RVA: usize = 0x078a_34d8;
const MODEL_BUCKETS_COUNT_RVA: usize = 0x076d_5cd4;

const ACTOR_MODEL_OFF: usize = 0x20;
const ACTOR_VAR_HANDLE_OFF: usize = 0x9c;
const MODEL_NAME64_OFF: usize = 0x60;
const MODEL_HASH32_OFF: usize = 0x21c;

const PRESET_A_HASH64: u64 = 0x9546_0bfd_b390_7738;
const OUTFIT_1_KEY: u32 = 0xefe7_506b;
const OUTFIT_1_HASH: u32 = 0x8241_e9c0;
const OUTFIT_2_KEY: u32 = 0x022c_f4f6;
const OUTFIT_2_HASH: u32 = 0x181b_1544;
const OUTFIT_3_KEY: u32 = 0x1c41_2922;
const OUTFIT_3_HASH: u32 = 0x6e97_c26c;
const OUTFIT_4_KEY: u32 = 0x1560_278d;
const OUTFIT_4_HASH: u32 = 0x6514_af66;
const OUTFIT_5_KEY: u32 = 0xab2b_81a2;
const OUTFIT_5_HASH: u32 = 0x52cf_0adb;
const OUTFIT_6_KEY: u32 = 0x363f_aaa8;
const OUTFIT_6_HASH: u32 = 0x4798_f46f;
const OUTFIT_7_KEY: u32 = 0xed9e_ca8e;
const OUTFIT_7_HASH: u32 = 0x375a_53f2;
const OUTFIT_8_KEY: u32 = 0xfc11_5da0;
const OUTFIT_8_HASH: u32 = 0x2c29_3d90;
const OUTFIT_9_KEY: u32 = 0xa63d_b1fa;
const OUTFIT_9_HASH: u32 = 0x19d7_98ed;
const BASE_SET_HASH: u32 = 0xde17_2cc1;
const FALLBACK_OUTFIT_HASH: u32 = 0x42de_0674;

const MAX_LOG_LINES: usize = 20_000;
const TICK_INTERVAL: Duration = Duration::from_millis(50);
const STREAM_RETRY_INTERVAL: Duration = Duration::from_millis(1500);
const COMMIT_COOLDOWN: Duration = Duration::from_millis(750);
const FORCE_WINDOW: Duration = Duration::from_secs(30);

const VERIFY_PROLOGUES: &[(&str, usize, [u8; 8])] = &[
    ("MODEL_BY_HASH", MODEL_BY_HASH_RVA, [0x56, 0x57, 0x55, 0x53, 0x48, 0x85, 0xc9, 0x74]),
    ("LOCK", LOCK_RVA, [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x55, 0x53]),
    ("UNLOCK", UNLOCK_RVA, [0x48, 0x8b, 0x01, 0xff, 0x49, 0x10, 0x75, 0x2a]),
    ("STREAM_REQ", STREAM_REQ_RVA, [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54]),
    ("ALLOC_REQ", ALLOC_REQ_RVA, [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48]),
    ("PREPARE_REQ", PREPARE_REQ_RVA, [0x56, 0x48, 0x83, 0xec, 0x30, 0x89, 0xce, 0x48]),
    ("ATTACH_REQ", ATTACH_RVA, [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54]),
    ("ADD_ITEM", ADD_RVA, [0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54]),
    ("REMOVE_ITEM", REMOVE_RVA, [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x89]),
    ("COMMIT_REQ", COMMIT_RVA, [0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x81, 0xec]),
    ("RELEASE_REQ", RELEASE_RVA, [0x56, 0x48, 0x83, 0xec, 0x20, 0x89, 0xce, 0x48]),
    ("STORE_FIND", STORE_FIND_RVA, [0x0f, 0xb6, 0xc1, 0x48, 0x8d, 0x0c, 0x40, 0xc1]),
    ("VAR_OBJ", VAR_OBJ_RVA, [0x89, 0xc8, 0x25, 0x00, 0x00, 0x3e, 0x00, 0x3d]),
    ("CB_A_INVOKE", CB_A_INVOKE_RVA, [0x56, 0x48, 0x83, 0xec, 0x60, 0x8b, 0x01, 0x48]),
    ("CB_A_CLONE", CB_A_CLONE_RVA, [0x48, 0x85, 0xc9, 0x74, 0x0a, 0x8b, 0x02, 0x89]),
    ("CB_B_INVOKE", CB_B_INVOKE_RVA, [0x8b, 0x09, 0xe9, 0x99, 0x92, 0xfd, 0xff, 0xcc]),
    ("CB_B_CLONE", CB_B_CLONE_RVA, [0x48, 0x85, 0xc9, 0x74, 0x04, 0x8b, 0x02, 0x89]),
    ("CB_DESTROY", CB_DESTROY_RVA, [0xc3, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc]),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TargetOutfit {
    stream_key: u32,
    outfit_hash: u32,
}

struct OutfitState {
    target: TargetOutfit,
    last_tick: Option<Instant>,
    last_actor: usize,
    last_non_matching_actor: usize,
    force_until: Option<Instant>,
    last_stream_req: Option<Instant>,
    last_stream_log: Option<Instant>,
    last_commit: Option<Instant>,
    target_stream_handle: u16,
    base_stream_handle: u16,
    logged_wearing: bool,
    logged_in_flight: bool,
    commits: u32,
}

impl OutfitState {
    fn new(target: TargetOutfit) -> Self {
        Self {
            target,
            last_tick: None,
            last_actor: 0,
            last_non_matching_actor: 0,
            force_until: None,
            last_stream_req: None,
            last_stream_log: None,
            last_commit: None,
            target_stream_handle: 0,
            base_stream_handle: 0,
            logged_wearing: false,
            logged_in_flight: false,
            commits: 0,
        }
    }
}

#[repr(C, align(16))]
struct Callback {
    data: *const u32,
    invoke: usize,
    clone: usize,
    destroy: usize,
}

static BASE: AtomicUsize = AtomicUsize::new(0);
static LOCK: AtomicUsize = AtomicUsize::new(0);
static ATTACH: AtomicUsize = AtomicUsize::new(0);
static ADD: AtomicUsize = AtomicUsize::new(0);
static LOG: AtomicBool = AtomicBool::new(false);
static LINES: AtomicUsize = AtomicUsize::new(0);
static TICK_DIV: AtomicUsize = AtomicUsize::new(0);
static STATE: Mutex<Option<OutfitState>> = Mutex::new(None);
static SEEN: Mutex<Option<HashSet<(usize, u64, u32, u32)>>> = Mutex::new(None);
static REQUESTS: Mutex<Option<HashMap<u32, (usize, u64)>>> = Mutex::new(None);

thread_local! {
    static OURS: Cell<bool> = const { Cell::new(false) };
}

struct OursGuard;

impl OursGuard {
    fn enter() -> Self {
        OURS.with(|o| o.set(true));
        Self
    }
}

impl Drop for OursGuard {
    fn drop(&mut self) {
        OURS.with(|o| o.set(false));
    }
}

/// Installs the outfit override and optional clothing-request logger on the
/// mapped image at `base`, using the host loader's `detour` function.
/// Call before the executable entry point starts.
pub fn install<F, E>(base: usize, mut detour: F)
where
    F: FnMut(usize, &[u8], &[usize], usize, &'static AtomicUsize) -> Result<(), E>,
    E: std::fmt::Display,
{
    let log = std::env::var("BBC_MOD_OUTFIT_LOG").is_ok_and(|v| v.trim() == "1");
    let raw = std::env::var("BBC_MOD_OUTFIT").unwrap_or_default();
    let target = parse_outfit(&raw);

    if !log && target.is_none() {
        return;
    }
    LOG.store(log, Ordering::Relaxed);
    BASE.store(base, Ordering::Relaxed);

    let verified = target.is_some() && {
        let mut ok = true;
        for &(name, rva, expected) in VERIFY_PROLOGUES {
            // SAFETY: `rva` lies inside mapped image `.text`, read before patching.
            let actual = unsafe { std::slice::from_raw_parts((base + rva) as *const u8, expected.len()) };
            if actual != expected {
                tracing::warn!(
                    "wardrobe: {name} prologue mismatch ({actual:02x?} != {expected:02x?}): outfit override off"
                );
                ok = false;
                break;
            }
        }
        ok
    };

    if log {
        let placed = detour(base + ATTACH_RVA, &ATTACH_ENTRY, &[], attach_hook as *const () as usize, &ATTACH)
            .and_then(|()| detour(base + ADD_RVA, &ADD_ENTRY, &[], add_hook as *const () as usize, &ADD));
        match placed {
            Ok(()) => tracing::info!("wardrobe: outfit observer enabled (BBC_MOD_OUTFIT_LOG=1)"),
            Err(e) => tracing::warn!("wardrobe: outfit observer hooks failed: {e}"),
        }
    }

    let Some(target) = target.filter(|_| verified) else {
        return;
    };

    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(OutfitState::new(target));

    match detour(base + LOCK_RVA, &LOCK_ENTRY, &[], lock_hook as *const () as usize, &LOCK) {
        Ok(()) => {
            tracing::info!(
                "wardrobe: outfit override enabled: target={:#010x} key={:#010x}",
                target.outfit_hash,
                target.stream_key
            );
        }
        Err(e) => {
            *STATE.lock().unwrap_or_else(|e| e.into_inner()) = None;
            tracing::warn!("wardrobe: lock hook failed: {e}; outfit override off");
        }
    }
}

fn parse_hex_u32(s: &str) -> Option<u32> {
    let t = s.trim();
    let t = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
    u32::from_str_radix(t, 16).ok()
}

fn parse_outfit(raw: &str) -> Option<TargetOutfit> {
    let s = raw.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("0") || s.eq_ignore_ascii_case("off") {
        return None;
    }
    match s.to_ascii_lowercase().as_str() {
        "outfit-1" | "outfit_1" | "1" => Some(TargetOutfit { stream_key: OUTFIT_1_KEY, outfit_hash: OUTFIT_1_HASH }),
        "outfit-2" | "outfit_2" | "2" => Some(TargetOutfit { stream_key: OUTFIT_2_KEY, outfit_hash: OUTFIT_2_HASH }),
        "outfit-3" | "outfit_3" | "3" => Some(TargetOutfit { stream_key: OUTFIT_3_KEY, outfit_hash: OUTFIT_3_HASH }),
        "outfit-4" | "outfit_4" | "4" => Some(TargetOutfit { stream_key: OUTFIT_4_KEY, outfit_hash: OUTFIT_4_HASH }),
        "outfit-5" | "outfit_5" | "5" => Some(TargetOutfit { stream_key: OUTFIT_5_KEY, outfit_hash: OUTFIT_5_HASH }),
        "outfit-6" | "outfit_6" | "6" => Some(TargetOutfit { stream_key: OUTFIT_6_KEY, outfit_hash: OUTFIT_6_HASH }),
        "outfit-7" | "outfit_7" | "7" => Some(TargetOutfit { stream_key: OUTFIT_7_KEY, outfit_hash: OUTFIT_7_HASH }),
        "outfit-8" | "outfit_8" | "8" => Some(TargetOutfit { stream_key: OUTFIT_8_KEY, outfit_hash: OUTFIT_8_HASH }),
        "outfit-9" | "outfit_9" | "9" => Some(TargetOutfit { stream_key: OUTFIT_9_KEY, outfit_hash: OUTFIT_9_HASH }),
        _ => {
            if let Some((a, b)) = s.split_once(':') {
                if let (Some(key), Some(outfit)) = (parse_hex_u32(a), parse_hex_u32(b)) {
                    return Some(TargetOutfit { stream_key: key, outfit_hash: outfit });
                }
            } else if let Some(outfit) = parse_hex_u32(s) {
                return Some(TargetOutfit { stream_key: 0, outfit_hash: outfit });
            }
            tracing::warn!("wardrobe: invalid BBC_MOD_OUTFIT={s} (expected outfit-1..outfit-9, <key>:<outfit>, or <outfit>)");
            None
        }
    }
}

unsafe fn read<T: Copy>(at: usize) -> Option<T> {
    if at < 0x10000 {
        return None;
    }
    // SAFETY: caller ensures `at` lies in readable mapped memory.
    Some(unsafe { std::ptr::read_unaligned(at as *const T) })
}

extern "system" fn lock_hook(object: usize, rdx: usize, r8: usize, r9: usize) -> u64 {
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { std::mem::transmute(LOCK.load(Ordering::Acquire)) };
    let r = original(object, rdx, r8, r9);
    let base = BASE.load(Ordering::Relaxed);
    if base != 0 && object == base + SCRIPT_LOCK_RVA && !OURS.with(|o| o.get()) {
        if TICK_DIV.fetch_add(1, Ordering::Relaxed) & 0xf == 0 {
            let actor = unsafe { read::<usize>(base + PLAYER_ACTOR_RVA) }.unwrap_or(0);
            if actor != 0 {
                tick(base, actor);
            }
        }
    }
    r
}

fn tick(base: usize, actor: usize) {
    let Ok(mut guard) = STATE.try_lock() else {
        return;
    };
    let Some(state) = guard.as_mut() else {
        return;
    };
    let now = Instant::now();
    if state.last_tick.is_some_and(|t| now.duration_since(t) < TICK_INTERVAL) {
        return;
    }
    state.last_tick = Some(now);

    let _ours = OursGuard::enter();

    let Some(hash32) = (unsafe {
        read::<usize>(actor + ACTOR_MODEL_OFF).and_then(|mi| read::<u32>(mi + MODEL_HASH32_OFF))
    }) else {
        return;
    };
    if hash32 == 0 {
        return;
    }

    let Some(records) = (unsafe { model_outfits(base, hash32) }) else {
        return;
    };
    let Some(&(found_key, _)) = records.iter().find(|&&(_, outfit)| outfit == state.target.outfit_hash) else {
        if state.last_non_matching_actor != actor {
            state.last_non_matching_actor = actor;
            tracing::info!(
                "wardrobe: actor {actor:#x} model {hash32:#010x} has no target {:#010x} ({} entries): waiting",
                state.target.outfit_hash,
                records.len()
            );
        }
        return;
    };
    let target_key = if state.target.stream_key != 0 {
        state.target.stream_key
    } else {
        found_key
    };
    let target_outfit = state.target.outfit_hash;

    if state.last_actor != actor {
        state.last_actor = actor;
        state.force_until = None;
        state.logged_wearing = false;
        state.logged_in_flight = false;
        state.commits = 0;
        tracing::info!(
            "wardrobe: tracking actor {actor:#x} (model {hash32:#010x}, {} outfits, target {target_outfit:#010x} key {target_key:#010x})",
            records.len()
        );
    }

    let Some(var_handle) = (unsafe { read::<u32>(actor + ACTOR_VAR_HANDLE_OFF) }) else {
        return;
    };
    let var_obj_fn: extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(base + VAR_OBJ_RVA) };
    let var_obj = var_obj_fn(var_handle);
    if var_obj < 0x10000 {
        return;
    }

    let worn_pieces = unsafe { read_worn_pieces(var_obj) };
    if worn_pieces.is_empty() {
        return;
    }

    let force_until = *state.force_until.get_or_insert_with(|| now + FORCE_WINDOW);
    let in_force_window = now < force_until;

    if worn_pieces.iter().any(|&(_, outfit)| outfit == target_outfit) {
        if !state.logged_wearing {
            state.logged_wearing = true;
            state.logged_in_flight = false;
            tracing::info!(
                "wardrobe: applied target {target_outfit:#010x} on actor {actor:#x}; active: {}",
                format_worn(&worn_pieces)
            );
        }
        return;
    }

    let mut to_remove: Vec<u32> = Vec::new();
    let mut needs_dress = false;
    for &(item_hash, outfit_hash) in &worn_pieces {
        let remove_it = outfit_hash != 0
            && outfit_hash != target_outfit
            && (in_force_window
                || outfit_hash == FALLBACK_OUTFIT_HASH
                || records.iter().any(|&(_, o)| o == outfit_hash));
        if remove_it {
            needs_dress = true;
            if item_hash != 0 && !to_remove.contains(&item_hash) {
                to_remove.push(item_hash);
            }
            if !to_remove.contains(&outfit_hash) {
                to_remove.push(outfit_hash);
            }
        }
    }
    if !needs_dress {
        return;
    }
    state.logged_wearing = false;

    if unsafe { read::<usize>(base + STORE_ARRAY_RVA) }.unwrap_or(0) == 0 {
        return;
    }
    let lock_orig: extern "system" fn(usize) = unsafe { std::mem::transmute(LOCK.load(Ordering::Acquire)) };
    let unlock_fn: extern "system" fn(usize) = unsafe { std::mem::transmute(base + UNLOCK_RVA) };
    let store_find: extern "system" fn(u8, u32) -> usize = unsafe { std::mem::transmute(base + STORE_FIND_RVA) };

    lock_orig(base + REQUEST_LOCK_RVA);
    let target_entry = store_find(0, target_outfit);
    let target_count = unsafe { read::<u32>(target_entry + 0x3c) }.unwrap_or(0);
    let base_entry = store_find(0, BASE_SET_HASH);
    let base_count = unsafe { read::<u32>(base_entry + 0x3c) }.unwrap_or(0);
    let in_flight = unsafe { has_in_flight_request(base, target_outfit) };
    unlock_fn(base + REQUEST_LOCK_RVA);

    if target_count == 0 || base_count == 0 {
        if state.last_stream_req.is_none_or(|t| now.duration_since(t) >= STREAM_RETRY_INTERVAL) {
            state.last_stream_req = Some(now);
            let slot = unsafe { request_outfit_stream(base, target_key, target_count == 0, base_count == 0, state) };
            if state.last_stream_log.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(5)) {
                state.last_stream_log = Some(now);
                tracing::info!(
                    "wardrobe: streaming {target_outfit:#010x} (key {target_key:#010x}): slot={slot:#x}, \
                     target_cnt={target_count} h={:#06x}, base_cnt={base_count} h={:#06x}",
                    state.target_stream_handle,
                    state.base_stream_handle
                );
            }
        }
        return;
    }

    if in_flight {
        if !state.logged_in_flight {
            state.logged_in_flight = true;
            tracing::info!("wardrobe: request for {target_outfit:#010x} in flight");
        }
        return;
    }

    if state.last_commit.is_some_and(|t| now.duration_since(t) < COMMIT_COOLDOWN) {
        return;
    }

    let Some(actor_handle) = (unsafe { actor_pool_handle(base, actor) }) else {
        tracing::warn!("wardrobe: failed to resolve pool handle for actor {actor:#x}");
        return;
    };

    let alloc_fn: extern "system" fn(*mut u32, *mut u8, u8) = unsafe { std::mem::transmute(base + ALLOC_REQ_RVA) };
    let prepare_fn: extern "system" fn(u32) -> u8 = unsafe { std::mem::transmute(base + PREPARE_REQ_RVA) };
    let attach_fn: extern "system" fn(usize, u32, u8) -> u8 = unsafe { std::mem::transmute(base + ATTACH_RVA) };
    let remove_fn: extern "system" fn(u32, u32) -> u8 = unsafe { std::mem::transmute(base + REMOVE_RVA) };
    let add_fn: extern "system" fn(*const [u32; 2], u32, u8, u8) -> u8 = unsafe { std::mem::transmute(base + ADD_RVA) };
    let commit_fn: extern "system" fn(u32, u8, *const Callback, *const Callback) -> u8 =
        unsafe { std::mem::transmute(base + COMMIT_RVA) };
    let release_fn: extern "system" fn(u32) = unsafe { std::mem::transmute(base + RELEASE_RVA) };

    let mut req_id: u32 = 0xffff;
    let mut found_existing: u8 = 0;
    alloc_fn(&mut req_id, &mut found_existing, 2);
    if (req_id as u16) == 0xffff {
        state.last_commit = Some(now);
        return;
    }

    if prepare_fn(req_id) == 0 {
        if found_existing == 0 {
            release_fn(req_id);
        }
        state.last_commit = Some(now);
        return;
    }

    if attach_fn(actor, req_id, 0) == 0 {
        if found_existing == 0 {
            release_fn(req_id);
        }
        state.last_commit = Some(now);
        return;
    }

    for &h in &to_remove {
        remove_fn(h, req_id);
    }

    let pair: [u32; 2] = [target_outfit, 0];
    if add_fn(&pair, req_id, 0, 0) == 0 {
        if found_existing == 0 {
            release_fn(req_id);
        }
        state.last_commit = Some(now);
        return;
    }

    let data_a: [u32; 2] = [actor_handle, req_id];
    let data_b: [u32; 1] = [req_id];
    let cb_a = Callback {
        data: data_a.as_ptr(),
        invoke: base + CB_A_INVOKE_RVA,
        clone: base + CB_A_CLONE_RVA,
        destroy: base + CB_DESTROY_RVA,
    };
    let cb_b = Callback {
        data: data_b.as_ptr(),
        invoke: base + CB_B_INVOKE_RVA,
        clone: base + CB_B_CLONE_RVA,
        destroy: base + CB_DESTROY_RVA,
    };
    let ok = commit_fn(req_id, 1, &cb_a, &cb_b);
    state.last_commit = Some(now);
    state.commits += 1;
    state.logged_in_flight = false;

    tracing::info!(
        "wardrobe: committed #{} req={req_id:#010x} actor={actor:#x} target={target_outfit:#010x} \
         removed={} ok={ok}",
        state.commits,
        to_remove.len()
    );
}

unsafe fn request_outfit_stream(
    base: usize,
    target_key: u32,
    need_target: bool,
    need_base: bool,
    state: &mut OutfitState,
) -> u32 {
    if unsafe { read::<u32>(base + MODEL_BUCKETS_COUNT_RVA) }.unwrap_or(0) == 0 {
        return 0x3f_ffff;
    }
    let model_by_hash: extern "system" fn(u64, *mut u32, u32) -> usize =
        unsafe { std::mem::transmute(base + MODEL_BY_HASH_RVA) };
    let mut slot: u32 = 0x3f_ffff;
    let arch = model_by_hash(PRESET_A_HASH64, &mut slot, 0);
    if arch == 0 || (slot & 0x3f_ffff) == 0x3f_ffff {
        return slot;
    }

    let stream_req: extern "system" fn(
        *mut u16,
        *const u32,
        *const [u8; 12],
        *const u32,
        u8,
        u8,
        u8,
        *const [u8; 16],
    ) = unsafe { std::mem::transmute(base + STREAM_REQ_RVA) };

    let zero12 = [0u8; 12];
    let zero16 = [0u8; 16];

    if need_target {
        stream_req(
            &mut state.target_stream_handle,
            &slot,
            &zero12,
            &target_key,
            6,
            1,
            1,
            &zero16,
        );
    }
    if !need_target && need_base && target_key != OUTFIT_1_KEY {
        let default_key = OUTFIT_1_KEY;
        stream_req(
            &mut state.base_stream_handle,
            &slot,
            &zero12,
            &default_key,
            6,
            1,
            1,
            &zero16,
        );
    }
    slot
}

unsafe fn model_outfits(base: usize, model_hash32: u32) -> Option<Vec<(u32, u32)>> {
    let tbl = unsafe { read::<usize>(base + OUTFIT_TABLE_RVA) }?;
    let cap = unsafe { read::<u32>(tbl) }?;
    if cap == 0 || !cap.is_power_of_two() || cap > 1 << 20 {
        return None;
    }
    let ents = unsafe { read::<usize>(tbl + 8) }?;
    let mask = cap - 1;
    let mut slot = model_hash32 & mask;
    for _ in 0..cap {
        let entry = ents + slot as usize * 24;
        let key = unsafe { read::<u32>(entry) }?;
        if key == 0 {
            return None;
        }
        if key == model_hash32 {
            let count = unsafe { read::<u32>(entry + 0xc) }?.min(512) as usize;
            let recs = unsafe { read::<usize>(entry + 0x10) }?;
            let mut out = Vec::with_capacity(count);
            for i in 0..count {
                let rec = recs + i * 0x20;
                let k = unsafe { read::<u32>(rec) }.unwrap_or(0);
                let h = unsafe { read::<u32>(rec + 4) }.unwrap_or(0);
                out.push((k, h));
            }
            return Some(out);
        }
        slot = (slot + 1) & mask;
    }
    None
}

unsafe fn read_worn_pieces(var_obj: usize) -> Vec<(u32, u32)> {
    let n = unsafe { read::<u32>(var_obj + 0x160) }.unwrap_or(0).min(256) as usize;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let piece = unsafe {
            read::<usize>(var_obj + 0x168 + (i / 3) * 8)
                .and_then(|page| read::<usize>(page + (i % 3) * 0x28 + 8))
        };
        if let Some(p) = piece {
            let item = unsafe { read::<u32>(p) }.unwrap_or(0);
            let outfit = unsafe { read::<u32>(p + 0x10) }.unwrap_or(0);
            out.push((item, outfit));
        } else {
            out.push((0, 0));
        }
    }
    out
}

fn format_worn(pieces: &[(u32, u32)]) -> String {
    let mut runs: Vec<(u32, usize)> = Vec::new();
    for &(_, outfit) in pieces {
        match runs.last_mut() {
            Some((h, c)) if *h == outfit => *c += 1,
            _ => runs.push((outfit, 1)),
        }
    }
    runs.iter()
        .map(|(h, c)| format!("{h:#010x}x{c}"))
        .collect::<Vec<_>>()
        .join(" ")
}

unsafe fn has_in_flight_request(base: usize, target_outfit: u32) -> bool {
    let count = unsafe { read::<u32>(base + REQUEST_COUNT_RVA) }.unwrap_or(0).min(4096) as usize;
    let entries = base + REQUEST_ENTRIES_RVA;
    for i in 0..count {
        let e = entries + i * 0x80;
        let alloc = unsafe { read::<u8>(e + 0x7a) }.unwrap_or(0);
        let released = unsafe { read::<u8>(e + 0x7e) }.unwrap_or(1);
        if alloc != 1 || released != 0 {
            continue;
        }
        let n = unsafe { read::<u32>(e + 0x4c) }.unwrap_or(0).min(512) as usize;
        let Some(arr) = (unsafe { read::<usize>(e + 0x50) }) else {
            continue;
        };
        for j in 0..n {
            if unsafe { read::<u32>(arr + j * 8) } == Some(target_outfit) {
                return true;
            }
        }
    }
    false
}

unsafe fn actor_pool_handle(base: usize, actor: usize) -> Option<u32> {
    let pool = unsafe { read::<usize>(base + ACTOR_POOL_RVA) }?;
    let storage = unsafe { read::<usize>(pool) }?;
    let stride = unsafe { read::<u32>(pool + 8) }? as usize;
    if stride == 0 || actor < storage {
        return None;
    }
    let idx = ((actor - storage) / stride) as u32 & 0x1_ffff;
    let gen_arr = unsafe { read::<usize>(pool + 0x28) }?;
    let generation = unsafe { read::<u32>(gen_arr + idx as usize * 4) }?;
    Some((generation & 0x07fe_0000) | idx)
}

fn first_time(key: (usize, u64, u32, u32)) -> bool {
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    seen.get_or_insert_with(HashSet::new).insert(key)
}

fn model_of(actor: usize) -> u64 {
    unsafe {
        read::<usize>(actor + ACTOR_MODEL_OFF)
            .and_then(|mi| read::<u64>(mi + MODEL_NAME64_OFF))
            .unwrap_or(0)
    }
}

fn log_line(text: std::fmt::Arguments) {
    if LOG.load(Ordering::Relaxed) && LINES.fetch_add(1, Ordering::Relaxed) < MAX_LOG_LINES {
        tracing::info!("wardrobe: {text}");
    }
}

extern "system" fn attach_hook(actor: usize, id: usize, mode: usize, r9: usize) -> u64 {
    let model = if actor == 0 { 0 } else { model_of(actor) };
    let id32 = id as u32;
    if actor != 0 {
        let mut map = REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
        let map = map.get_or_insert_with(HashMap::new);
        if map.len() > 100_000 {
            map.clear();
        }
        map.insert(id32, (actor, model));
    }
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { std::mem::transmute(ATTACH.load(Ordering::Acquire)) };
    let ok = original(actor, id, mode, r9);
    if first_time((actor, model, u32::MAX, mode as u8 as u32)) {
        log_line(format_args!(
            "attach req={id32:#010x} actor={actor:#x} model={model:#018x} mode={} -> {}",
            mode as u8, ok as u8
        ));
    }
    ok
}

extern "system" fn add_hook(pair: usize, id: usize, f1: usize, f2: usize) -> u64 {
    let (item, extra) = unsafe { (read::<u32>(pair).unwrap_or(0), read::<u32>(pair + 4).unwrap_or(0)) };
    let id32 = id as u32;
    let (actor, model) = REQUESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(&id32).copied())
        .unwrap_or((0, 0));
    let original: extern "system" fn(usize, usize, usize, usize) -> u64 =
        unsafe { std::mem::transmute(ADD.load(Ordering::Acquire)) };
    let ok = original(pair, id, f1, f2);
    if !first_time((actor, model, item, extra)) {
        return ok;
    }
    log_line(format_args!(
        "add item={item:#010x} extra={extra:#x} req={id32:#010x} actor={actor:#x} model={model:#018x} flags={},{} -> {}",
        f1 as u8, f2 as u8, ok as u8
    ));
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_outfit_presets_and_hex() {
        assert_eq!(parse_outfit(""), None);
        assert_eq!(parse_outfit("off"), None);
        assert_eq!(
            parse_outfit("outfit-1"),
            Some(TargetOutfit { stream_key: OUTFIT_1_KEY, outfit_hash: OUTFIT_1_HASH })
        );
        assert_eq!(
            parse_outfit("outfit-2"),
            Some(TargetOutfit { stream_key: OUTFIT_2_KEY, outfit_hash: OUTFIT_2_HASH })
        );
        assert_eq!(
            parse_outfit("0x11223344:0x55667788"),
            Some(TargetOutfit { stream_key: 0x1122_3344, outfit_hash: 0x5566_7788 })
        );
        assert_eq!(
            parse_outfit("0x55667788"),
            Some(TargetOutfit { stream_key: 0, outfit_hash: 0x5566_7788 })
        );
        assert_eq!(parse_outfit("nope"), None);
    }
}
