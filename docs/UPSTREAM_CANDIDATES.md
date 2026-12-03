# Changes KONTRA could take

CONTRA fixes that would also help KONTRA (DerpcatMusic/KONTRA), checked
against KONTRA `1e4427064` (2026-12-02). **None of these has been sent.**
They go only when the maintainer of this repository says so, one small PR
each, on a branch made from KONTRA's own `main`, without CONTRA's renames
or scope cuts.

Item 1 lives in the windowing code KONTRA takes from Matari-Audio's MORF
repository (formerly MUI; pinned by git in its `Cargo.toml`; CONTRA
vendors MORF `e53b1a5` as `vendor/moose-baseview`). On that revision, CONTRA's probes
have not yet been re-run without it; until they are, CONTRA keeps it as a
cheap safety net and it is not offered.

No longer candidates, since KONTRA has them in its own form: the X11
window open timeout (its window thread no longer waits on the open or on
any request at all), and the KSP decimal literal clamp.

| # | Change | Where in CONTRA | Why KONTRA needs it |
| :--- | :--- | :--- | :--- |
| 1 | X11 viewability safety net | `vendor/moose-baseview/src/platform/x11/event_loop.rs` (`VIEWABLE_PROBE`, `server_says_viewable`), `visibility_tree.rs` (`mark_viewable`) | KONTRA took only the STRUCTURE_NOTIFY half of the earlier PR. When a host maps its frame without an event reaching the plugin (reparenting WMs, a DAW session reopened), the editor waits for its first frame forever. The probe asks the server every 200 ms while the window is alive but not known viewable. |
| 3 | Graphics libraries on the plugin's RPATH | `flake.nix` (`runtimeLibs`, `dontPatchELF`, `postFixup`) | `x11-dl` dlopens `libX11-xcb.so.1` by name, which NixOS does not put on any search path: the "opening library failed (libX11-xcb.so.1)" blank window from the 0.6.5 report. The same holds for Vulkan, EGL, xkbcommon and Wayland. Patching their store paths into the `.so` lets it open in any host. |
| 5 | Bare CLAP/VST3 probe hosts and the Xvfb UI checks | `tools/clap-probe`, `tools/vst3-probe`, `flake.nix` `checks` | They open the editor the way DAWs do (embedded while hidden, then framed and mapped by a WM; reopened; reloaded) and fail when it never draws. They caught 1, and the open timeout KONTRA has since fixed, without a DAW. |

Not candidates: the telemetry/reporting removal (KONTRA's choice), the
scope cuts and renames, Linux-only target pruning, and the Rust port of
tooling. These are CONTRA's direction, not fixes.
