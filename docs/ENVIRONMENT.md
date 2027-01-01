# Rustidian environment variables

Rustidian does not load `.env` files. Set only a variable you need in the
shell or test runner environment. Never put API keys in these variables.

## Runtime

`RUSTIDIAN_DEFAULT_VAULT=/path/to/vault`

Open this vault when no vault or file argument is given.

`RUSTIDIAN_WAYLAND=1`

Keep a native Wayland window. By default Linux sessions use XWayland
where possible because winit file drops reach only X11 windows.

## Diagnostics

`RUSTIDIAN_FRAME_LOG=/tmp/rustidian-frames.log`

Append per-frame UI timings to this file.

`RUSTIDIAN_TRACE_COMMANDS=1`

Print command-harness trace lines during GUI checks.

## Test-only hooks

`tests/gui_smoke.py` supplies safe isolated values for these itself. Do
not set them for normal use.

```sh
RUSTIDIAN_UI_PROBE=/tmp/rustidian-ui-probe.json
RUSTIDIAN_ELSEWHERE_ROOT=/tmp/rustidian-home
RUSTIDIAN_STABLE_UNICODE=1
RUSTIDIAN_TEST_IO_GATE=/tmp/rustidian-io-gate
```
