# Client commonization policy (next cycle)

Status: project-owner directive, 2026-12-16. Applies from the next
development cycle. It does not change the current 24 h soak target or
the current release artifacts. No code/build/soak change is made under
this policy yet.

## 1. Policy (authoritative)

- Linux and Windows WSTP clients are maintained with **common source,
  common CLI, and a common Cargo workspace** by default.
- Do not over-optimize OS separation or binary size. Prioritize
  maintainability, feature commonality, and reuse of existing tests.
- OS-specific processing is separated only with conditional compilation
  (`cfg`), in small seams.
- Linux TUN functionality is a **client-only optional feature**.
- Windows TUN is **disabled for now**; the structure must not prevent
  future Windows TUN support.
- Some unused code or dependencies may remain; maintainability wins
  over aggressive removal.
- **Forbidden:** any TUN dependency or privilege requirement in the
  server side.
- Maintain the Linux musl fully static link and the Windows native
  build.
- The current 24 h soak target is unchanged; this policy applies from
  the next development cycle.

## 2. Current-state assessment (2026-12-16, before changes)

- The common WSTP client lives in the `wstp-experimental` crate, a
  workspace member alongside the server (`.` and `wstp`). The shared
  client CLI is `wstp/src/client_cli.rs` (`genkey`, `connect`,
  `socks5`, `http-connect`, `pubkey`, `admin-*`). The `wstp-client`
  binary is gated by the `client-bin` + `engineio-client` features and
  rejects `serve`; Linux and Windows use the same source/CLI.
- OS-specific code is already small and `cfg`-separated: file creation
  modes on Unix vs `icacls` hardening on Windows in `wstp/src/cli.rs`.
- There are **no TUN dependencies or TUN code in the integrated server
  or the client** (`Cargo.toml`/dependency tree: no `tun2socks`/`tun`;
  planning/doc mentions only). The Linux TUN PoC is separate in the
  research tree (`tun2socks`/`tun`, branch `research/tun-udp`
  `a2d899b`, design branch `research/tun-client-distribution`
  `b80db1a`).
- The server remains unprivileged and TUN-free. The integrated soak
  binary `af7083ba…`, frozen worktree `07bfb0d`, and `Cargo.lock` are
  untouched.
- Client artifacts: Linux musl `wstp-client` `8da1cb7c…`,
  Windows client `87bbcb17…` (evidence from the 2026-12-16 runs).
- The design branch's "separate repository if release engineering
  requires it" option is superseded by this policy: use a **workspace
  member/crate** in the common workspace.

## 3. Next-cycle implementation plan (not executed now)

1. Add the client TUN front-end as a workspace member/crate or an
   optional feature of the common client crate, **default off**. The
   Linux TUN artifact enables it; the Windows build does not. If the
   TUN feature is requested on Windows in the current build, fail
   closed with a clear "not supported in this build" message until
   future support is implemented.
2. Keep the common core/CLI. TUN is an adapter front-end (TUN
   read/write ⇄ SOCKS5/HTTP CONNECT → existing WSTP client), not a
   fork of transport/auth code.
3. OS-specific seams only in small adapters: TUN device creation/ioctl,
   `/dev/net/tun`, privilege requirements, and operator-managed
   routing. Use `cfg(target_os)`/related cfg; no OS forks of the
   transport/CLI.
4. Guardrails: the server/integrated crate never enables TUN features.
   CI must verify an empty dependency tree for `tun2socks`/`tun` from
   the server/integrated package and binary markers/strings for
   server-only TUN markers. No server privilege.
5. Builds: Linux musl fully static; Windows native. CI builds both.
   Unused code/dependencies are acceptable; the default feature set
   must not pull TUN into the common client/server.
6. Tests: reuse the existing transport matrix/negatives/cleanup for
   the common client. Add Linux-only TUN tests (TCP/UDP content match,
   cleanup, negative ACL/privilege, no route/sysctl/firewall changes
   by the client). Verify the Windows build with TUN disabled and the
   common CLI working.
7. Future Windows TUN: keep a backend/feature seam and a documented
   privilege/routing boundary so adding it later does not require
   restructuring. Do not fake Windows TUN now.
8. Release/merge: any formal distribution/merge still requires
   separate approval. No master merge, tag, formal release, or
   production deployment without approval. The soak target, frozen
   worktree, binary, and `Cargo.lock` remain unchanged.

## 4. Constraints/guardrails

- No server-side TUN dependency or privilege; enforced by dependency
  tree and build checks, not by documentation alone.
- No raw-socket fallback or privilege escalation. TUN privilege is
  client-side, explicit (`CAP_NET_ADMIN`/`/dev/net/tun` where required)
  and operator-approved. Routing/sysctl/firewall changes are
  operator-managed or a separate, clearly scoped helper — never
  silent by the client.
- Fail closed if TUN/privilege is unavailable; never return a fake
  success. TUN capability does not bypass the egress/ACL policy.
- Client-only dependencies need license/NOTICE and, where appropriate,
  a separate client-only SBOM; the server SBOM must remain TUN-free.
- The 24 h soak and its frozen artifacts are not modified by this
  policy or its next-cycle work.

## 5. Approval/apply status

Recorded 2026-12-16 as a next-cycle policy. No implementation,
build, or soak change has been made under it yet. The next step is a
design review/small implementation PR on a dedicated branch, with the
guardrail checks above; merge/release still requires owner approval.