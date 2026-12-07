# Browser

Browsers are pluggable: Habitat drives any browser that speaks the Chrome
DevTools Protocol. Code: [`cdp.rs`](https://github.com/habitat-ai-labs/habitat/blob/main/crates/bodies/src/cdp.rs)
(the client) and [`browser.rs`](https://github.com/habitat-ai-labs/habitat/blob/main/crates/runtime/src/browser.rs)
(the tools).

## How a page is opened

```mermaid
flowchart LR
    T[browser.* tool<br/>on the host] --> C[CDP client]
    C -->|lightpanda| M[netmux stream into the VM]
    M --> L[Lightpanda<br/>127.0.0.1:9222 in the VM]
    L -->|--http-proxy| P[guest proxy] --> B[Broker] --> W[(Web)]
    C -->|cdp:wss://...| B2[Broker CONNECT, or direct on the host] --> R[Remote browser]
```

- **Lightpanda:** on the first browser call, the host asks `habitat-guest`
  (`browser` op) to start `lightpanda serve` on the VM's loopback with
  `--http-proxy` pointing at the guest proxy. The host then opens a stream
  *into* the VM through the serial tunnel (the tunnel carries streams both
  ways; host-opened streams may only reach the VM's loopback) and speaks CDP
  over it. The VM gets the tunnel even without allowed domains; the broker
  then refuses every host.
- **Remote:** `{{secret:NAME}}` placeholders in the address are filled on the
  host from granted secrets whose domains include the address's host. In a
  VM run, the connection is a `CONNECT` through the broker, so it is allowed
  and logged like any request.

The client opens one page per run (`Target.createTarget`,
`Target.attachToTarget` with `flatten`), navigates with `Page.navigate`,
waits for `document.readyState === "complete"`, and reads the page with
`Runtime.evaluate`. The page's HTML becomes text with links, like
`web.fetch`.

## The image

Lightpanda needs glibc 2.35 or newer, so the VM image (from `image-v0.2.0`)
is a minimal Ubuntu 24.04 built with `debootstrap`: Python, curl, git, CA
certificates, busybox, `habitat-guest` and Lightpanda (AGPL-3.0, shipped
unmodified as a separate program). Since `image-v0.3.0` the system is a
read-only disk read as needed ([Bodies](bodies.md)); VMs with Lightpanda get
1 GiB of memory, for pages heavy on JavaScript. CI builds it, boots it, and drives a JavaScript page with
Lightpanda before publishing.

## Not yet

- Screenshots (Lightpanda draws nothing; remote Chromium can).
- Approvals before irreversible clicks (pay, send, delete).
- Browser sessions kept between runs (cookies, logins) as part of the
  agent's history.
- A Chromium image for sites Lightpanda cannot render.
