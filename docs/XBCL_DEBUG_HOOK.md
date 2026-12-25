# XBCL video debugger: console and control hook

`xbcl-run32 <game> --window` is the video debugger. Its settings box has a **Console** tab (copy,
save, clear) and the same log is written to `xbcl-debug.log` next to the program.

To read or change things while it runs (for a person, a script or Claude), use two files beside
`xbcl-run32.exe`:

* **`xbcl-debug.log`**: read it. One line per event, timestamped in seconds; once a second it also
  prints GPU and kernel statistics with the frame rate.
* **`xbcl-command.txt`**: append commands, one per line. The player reads and empties the file about
  four times a second and answers in the log.

| Command | Effect |
| --- | --- |
| `set <key>=<value>` | change a setting now (same names as `xbcl-video.ini`, e.g. `set debug_view=textures`) |
| `save` | write the settings to `xbcl-video.ini` |
| `get` | print every setting in the log |
| `screenshot <file>` | save the current picture as a PNG |
| `restart` | save and relaunch the player |
| `log <text>` | add a line to the log |
| `threads` | log where every game thread is executing (on the next statistics tick) |

Setting names: `window_scale`, `filter` (smooth/sharp), `keep_aspect`, `fps_limit`, `show_fps`,
`debug_view` (normal/textures/vertex_colors/raw_surface), `amd.device`
(auto/rog_ally/rog_ally_x/steam_deck), `amd.power` (silent/performance/turbo/manual),
`amd.tdp_watts`, and the Vulkan switches `amd.*` / `nvidia.*` (`use_vulkan`, `prefer_this_gpu`,
`upscaler`). Everything except the window size applies instantly.
