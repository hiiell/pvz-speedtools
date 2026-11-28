# pvz_speedhack

External speed modifier for **Plants vs. Zombies: GOTY** (32-bit). The DLL hooks the Windows timer functions used by SexyAppFramework's game loop, replacing their values with a scaled virtual clock. No game files are modified.

Three functions are detoured: `QueryPerformanceCounter` and `GetTickCount` from `kernel32.dll`, and `timeGetTime` from `winmm.dll`. Hooks are installed on a background thread rather than under the loader lock, and are removed again on `DLL_PROCESS_DETACH`.

## Controls

| Key | Effect |
| --- | --- |
| `F1` | 1.0x (normal) |
| `F2` | 2.0x |
| `F3` | 3.0x |
| `END` | Remove hooks and stop the worker thread |

Each clock keeps an anchor point and returns:

```text
virtual_time = base_virtual + (current_real - base_real) * speed
```

When the multiplier changes, every anchor is moved to its current virtual time before the new speed takes effect. Switching speed does not produce a time jump. Repeated keydowns are ignored until the key is released.

## Building

The default target is set in `.cargo/config.toml`, so no `--target` flag is needed for the MSVC build.

```powershell
rustup target add i686-pc-windows-msvc
cargo build --release
```

Output:

- `target\i686-pc-windows-msvc\release\pvz_speedhack.dll`
- `target\i686-pc-windows-msvc\release\injector.exe`

Building with MSVC requires Visual Studio Build Tools with the "Desktop development with C++" workload for `link.exe` and the Windows SDK. `cargo check` works without it, but linking will fail.

If no MSVC linker is available, use MinGW-w64:

```powershell
rustup target add i686-pc-windows-gnu
$env:PATH = "C:\msys64\mingw32\bin;$env:PATH"   # adjust to your MinGW install
cargo build --release --target i686-pc-windows-gnu
```

## Usage

1. Start Plants vs. Zombies: GOTY (32-bit).
2. Run the injector with the same privilege level as the game:

   ```powershell
   .\target\i686-pc-windows-gnu\release\injector.exe
   ```

   The injector looks for `pvz_speedhack.dll` next to `injector.exe`; another path can be passed as the first argument. It finds `popcapgame1.exe` or `PlantsVsZombies.exe` and injects via `CreateRemoteThread(LoadLibraryA)`.
3. Use the hotkeys above.

The DLL can also be loaded by another injector, as long as the target process is 32-bit. It exports `pvz_speedhack_set_speed(f32)` and `pvz_speedhack_get_speed() -> f32` for tools that want to set the multiplier directly.

For personal use with a game you own.
