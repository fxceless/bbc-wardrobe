# bbc-wardrobe

Drop-in Rust runtime modules for a Windows compatibility layer providing two
opt-in, environment-controlled mods:

1. **Model swap (`src/model_swap.rs`)**: watches the runtime model hash map and
   remaps the primary actor's hash to a target model slot, copying the primary
   hash into the target archetype so script checks continue to match.
2. **Outfit override (`src/outfit_override.rs`)**: streams a target outfit key
   on demand (including non-default outfits that are not loaded in freeroam) and
   atomically replaces the active actor's worn outfit in a single variation
   request.

This repository contains no game files or assets. Both modules verify expected
instruction prologues in the mapped executable before touching any memory and
remain disabled unless enabled via environment variables.

## Integration

Add `bbc-wardrobe` as a dependency (or copy `src/model_swap.rs` and
`src/outfit_override.rs` directly into your launcher crate), then call both
installers after the executable image is mapped and before its entry point runs:

```rust
bbc_wardrobe::model_swap::install(image.base());
bbc_wardrobe::outfit_override::install(image.base(), |target, bytes, rip_rel, hook, orig| unsafe {
    // Forward to your loader's inline detour helper.
    loader::detour(target, bytes, rip_rel, hook, orig)
});
```

## Configuration

| Variable | Values | Effect |
|---|---|---|
| `BBC_MOD_SWAP` | `preset-a`, `preset-b`, `0x<u64>`, or `off` | Swaps the primary model slot to the selected model hash. |
| `BBC_MOD_OUTFIT` | `outfit-1` .. `outfit-9`, `<key_hex>:<outfit_hex>`, `<outfit_hex>`, or `off` | Streams the outfit key if needed and atomically applies the outfit to the player actor. |
| `BBC_MOD_DUMP_MODELS` | `1` | Read-only dump of the model table to `model-table.txt`. |
| `BBC_MOD_OUTFIT_LOG` | `1` | Read-only log of variation attach/add calls. |

### `preset-a` outfit presets

| Preset | Stream Key | Outfit Hash |
|---|---|---|
| `outfit-1` | `0xefe7506b` | `0x8241e9c0` |
| `outfit-2` | `0x022cf4f6` | `0x181b1544` |
| `outfit-3` | `0x1c412922` | `0x6e97c26c` |
| `outfit-4` | `0x1560278d` | `0x6514af66` |
| `outfit-5` | `0xab2b81a2` | `0x52cf0adb` |
| `outfit-6` | `0x363faaa8` | `0x4798f46f` |
| `outfit-7` | `0xed9eca8e` | `0x375a53f2` |
| `outfit-8` | `0xfc115da0` | `0x2c293d90` |
| `outfit-9` | `0xa63db1fa` | `0x19d798ed` |

Example launcher templates are in `scripts/`.

## Build check

```powershell
cargo test
```

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
