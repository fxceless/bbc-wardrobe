# bbc-wardrobe

Drop-in Rust runtime modules for a Windows compatibility layer providing two
opt-in, environment-controlled mods:

1. **Model swap (`src/model_swap.rs`)**: watches the runtime model hash map and
   remaps the primary actor's hash to a target model slot, copying the primary
   hash into the target archetype so script checks continue to match.
2. **Outfit override (`src/outfit_override.rs`)**: streams a target outfit key
   on demand (including non-default outfits that are not loaded automatically in
   freeroam) and atomically replaces the active actor's worn outfit in a single
   variation request.

This repository contains no game files or assets. Both modules verify expected
instruction prologues in the mapped executable before touching any memory and
stay disabled unless switched on via environment variables.

---

## Step 1: Add the modules to your launcher

### Option A — Add as a Cargo dependency (recommended)

1. Clone this repository beside your launcher workspace (or add it as a git
   dependency) and add it to your launcher app's `Cargo.toml`:

   ```toml
   [dependencies]
   bbc-wardrobe = { path = "../bbc-wardrobe" }
   ```

2. In your launcher's run routine, right after the executable image is mapped
   and imports are bound (and **before** jumping to the executable's entry
   point), install both modules:

   ```rust
   bbc_wardrobe::model_swap::install(image.base());
   bbc_wardrobe::outfit_override::install(image.base(), |target, bytes, rip_rel, hook, orig| unsafe {
       // Forward to your loader crate's inline detour helper.
       your_loader::detour(target, bytes, rip_rel, hook, orig)
   });
   ```

3. Build your launcher in release mode:

   ```powershell
   cargo build --release
   ```

### Option B — Copy the two source files directly

1. Copy `src/model_swap.rs` and `src/outfit_override.rs` into your launcher's
   `src/` directory.
2. Declare both modules in your launcher's `src/main.rs`:

   ```rust
   mod model_swap;
   mod outfit_override;
   ```

3. Call `crate::model_swap::install(image.base());` and
   `crate::outfit_override::install(image.base(), ...)` before starting the
   mapped executable, then build with `cargo build --release`.

---

## Step 2: Run the mods

Both mods are controlled purely by environment variables—no rebuild is needed to
switch presets or turn them off.

### Mod 1 — Model swap (`preset-a`)

Swaps the primary player model to `preset-a` (`0x95460bfdb3907738`).

- **New game (model swap only):**

  ```bat
  set BBC_MOD_SWAP=preset-a
  "path\to\launcher.exe" run "path\to\title.exe" --execute
  ```

- **Loaded save (model swap + `preset-a` default outfit):**
  Existing saves store the original character's outfit, so pair `preset-a` with
  `outfit-1` to replace the saved outfit automatically once you load in:

  ```bat
  set BBC_MOD_SWAP=preset-a
  set BBC_MOD_OUTFIT=outfit-1
  "path\to\launcher.exe" run "path\to\title.exe" --execute
  ```

### Mod 2 — `preset-a` + alternate outfit (`outfit-2`)

**Both** `BBC_MOD_SWAP=preset-a` and `BBC_MOD_OUTFIT=outfit-2` must be set
together:

```bat
set BBC_MOD_SWAP=preset-a
set BBC_MOD_OUTFIT=outfit-2
"path\to\launcher.exe" run "path\to\title.exe" --execute
```

What happens automatically after launch:

1. `model_swap` waits until the runtime model hash map settles, verifies the
   primary archetype's name field, and remaps the primary model slot to
   `preset-a`.
2. Once the player actor spawns and has initial clothing applied,
   `outfit_override` checks whether `outfit-2` (`0x181b1544`) and the base body
   set (`0xde172cc1`) are loaded in variation store 0.
3. Because `outfit-2` is a non-default outfit not loaded automatically in
   freeroam, `outfit_override` issues an on-demand streaming request for its
   key (`0x022cf4f6`) and waits until the store entry is populated.
4. Once loaded, it builds a single atomic variation request (mode `0`), strips
   conflicting worn entries (saved or default outfits), adds `0x181b1544`, and
   commits with completion/release callbacks. If the runtime later switches the
   actor back to another outfit in `preset-a`'s table, `outfit-2` is re-applied
   automatically.

### Switching outfits or turning mods off

- Try any of `preset-a`'s 9 outfits by changing `BBC_MOD_OUTFIT` to `outfit-1`
  through `outfit-9` (no rebuild required).
- To disable either mod, unset the variable or set it to `off` / `0`.
- Ready-to-edit batch templates are included in `scripts/`:
  - `scripts/launch-preset-a.bat` — model swap only
  - `scripts/launch-preset-a-outfit-1.bat` — `preset-a` + default outfit (`outfit-1`, recommended for loaded saves)
  - `scripts/launch-preset-a-outfit-2.bat` — `preset-a` + alternate outfit (`outfit-2`)
- **Tip:** if your launcher supports separate data/cache directories via
  environment variables, point modded runs at a separate copy so your unmodded
  saves remain untouched.

---

## Configuration reference

| Variable | Values | Effect |
|---|---|---|
| `BBC_MOD_SWAP` | `preset-a`, `preset-b`, `0x<u64>`, or `off` | Swaps the primary model slot to the selected 64-bit model hash. |
| `BBC_MOD_OUTFIT` | `outfit-1` .. `outfit-9`, `<key_hex>:<outfit_hex>`, `<outfit_hex>`, or `off` | Streams the outfit key on demand and atomically applies the outfit to the active player actor. |
| `BBC_MOD_DUMP_MODELS` | `1` | Read-only dump of the model table to `model-table.txt`. |
| `BBC_MOD_OUTFIT_LOG` | `1` | Read-only log of variation attach/add calls. |

### `preset-a` outfit presets

| Preset | Stream Key | Outfit Hash | Notes |
|---|---|---|---|
| `outfit-1` | `0xefe7506b` | `0x8241e9c0` | Default outfit (recommended with loaded saves) |
| `outfit-2` | `0x022cf4f6` | `0x181b1544` | Alternate outfit (streamed on demand) |
| `outfit-3` | `0x1c412922` | `0x6e97c26c` | Streamed on demand |
| `outfit-4` | `0x1560278d` | `0x6514af66` | Streamed on demand |
| `outfit-5` | `0xab2b81a2` | `0x52cf0adb` | Streamed on demand |
| `outfit-6` | `0x363faaa8` | `0x4798f46f` | Streamed on demand |
| `outfit-7` | `0xed9eca8e` | `0x375a53f2` | Freeroam outfit |
| `outfit-8` | `0xfc115da0` | `0x2c293d90` | Freeroam outfit |
| `outfit-9` | `0xa63db1fa` | `0x19d798ed` | Freeroam outfit |

---

## Troubleshooting

- **"prologue mismatch / code bytes mismatch" in the log**: your executable is
  a different build than the offsets compiled into these modules, so both mods
  intentionally left themselves off.
- **Outfit does not apply on a loaded save**: make sure **both** `BBC_MOD_SWAP=preset-a`
  and `BBC_MOD_OUTFIT=outfit-1` (or `outfit-2`) are set, and check the log for
  `wardrobe:` lines (`tracking actor`, `streaming ...`, `committed #1`, and
  `applied target`). Enable `BBC_MOD_OUTFIT_LOG=1` for detailed attach/add
  traces.

## Build check

```powershell
cargo test
```

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
