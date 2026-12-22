# Ramify

Ramify is a spatial browser. The current prototype opens a live local page on
a canvas; dragging a link onto empty canvas opens a second live page with a
line back to the source. It is not yet a general-purpose browser: only the
local fixture is allowed, and boards are not persisted.

## Try the live prototype

On Arch Linux x86_64 from the project root:

1. Start `python3 fixtures/serve.py` in one terminal.
2. In another terminal, set up the [local Cargo and CEF environment](docs/PLAN.md#cef-поставка-и-команды).
   On this checkout the verified CEF distribution is already staged under `target/cef-artifacts/`.
3. Run `cargo run --locked --features browser`. Give each run a fresh empty
   `RAMIFY_CEF_PROFILE` directory as shown in the setup. If the fixture is not
   on port 8000, set `RAMIFY_FIXTURE_PORT` to match.

For the bounded two-page diagnostic, append `-- --drag-smoke`. This drives the
app's input path and checks real Chromium drag callbacks, rendered frames and
cleanup; it does not exercise a physical mouse. To test XWayland and 50%
together, use `env -u WAYLAND_DISPLAY cargo run --locked --features browser -- --drag-smoke --zoom-50`.
Restart the fixture between diagnostic runs so its request counters start at zero.

## Run the local fixture

From the project root, using only Python 3 and its standard library:

```sh
python3 fixtures/serve.py --self-test
python3 fixtures/serve.py
```

The self-test prints `Fixture self-test passed.` and exits. It checks both
hostnames, routes, the slow response, and counter isolation over HTTP on a
temporary port, then shuts down its server. It does not run JavaScript or open
a browser.

The second command serves `http://localhost:8000/` and `http://127.0.0.1:8000/`
until Ctrl+C. Use `--port PORT` if 8000 is occupied. The listener binds IPv4
loopback only; `localhost` must resolve to IPv4 loopback or the client must
fall back to it. The two hostnames give distinct browser origins with no
off-machine fixture requests. Use direct loopback connections, without a proxy.

## Compare requests during acceptance

Use an isolated browser profile and one fixture run at a time. Open the source
and let its image and iframe finish loading. Take a counter snapshot from a
separate terminal without navigating either test page:

```sh
curl --noproxy '*' -fsS http://127.0.0.1:8000/counts
```

Run the same command while holding a drag over the canvas, then again after
the drop and after the target finishes loading. Compare the JSON values:

| Counter | On initial source load | While held or after cancellation | After one successful drop |
|---|---:|---:|---:|
| Documents: `GET /`, `GET /frame` | +1 each | +0 | +0 |
| Resources: `GET /image.svg`, `GET /frame-image.svg` | +1 each | +0 | +0 |
| Documents: `GET /target.html` | +0 | +0 | +1 |
| Resources: `GET /target-image.svg` | +0 | +0 | +1 |

Values are deltas from just before the named action, not absolute totals.
`/counts` does not count itself; requests are counted on arrival, grouped by
method and path across both hostnames, with query strings ignored. The iframe
document and its image have separate routes from both top-level pages.
Responses specify `no-store`; a server restart resets all counters. Do not
reload the source or visit the target separately during a measurement.
The counters report HTTP activity, not how many views an app creates.

For the manual canvas test, type into the source field, use
the lower anchor and drag the lower link onto empty canvas. Check for one new
card and one line, with the original text, scroll position and running tick
preserved. Repeat with Esc before release. On a successful drop, confirm the
target's ticks, text entry and scrolling are independent; check pointer and
keyboard input at 50% and 100% camera zoom. The source also exposes an image
link: drag should open `/target.html`, not the image itself.

Other controls let you test navigation separately from the drag:

- The normal links include same-host and other-host targets. In this prototype,
  `target=_blank` and `window.open` exercise popup blocking; they do not open
  new cards.
- The anchor changes the hash and scroll position; the select is a native
  control. The `pushState` button changes `?spa=N`. These actions need no
  new HTTP requests; Back can traverse the same-document history.
- Both redirect links first count their own `GET`, then `GET /target.html`
  on the appropriate loopback hostname. Neither is an external request.
- The form should show `POST accepted.` with `POST /submit` incrementing once
  and `GET /submit` unchanged. The slow link waits one second before responding.

No live browser, rendering, popup policy, drag routing, runtime isolation or
process cleanup in Ramify is verified by the fixture self-test.
