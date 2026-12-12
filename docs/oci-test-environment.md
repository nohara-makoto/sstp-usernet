# Rootless OCI test environment (sstp-usernet rig)

- 記録日: 2026-12-12
- 初版: 旧・低メモリVPS（Ubuntu 24.04、Podman 4.9.3）。下記「新環境（現行）」へ移行済み。
- 対象: `tests/oci/` リグの前提環境とトポロジ。実測結果は `docs/oci-test-results.md`。

## 新環境（現行、2026-12-12 実測）

| 項目 | 値（実測） |
|---|---|
| ホスト | `mail`, Debian GNU/Linux 13 (trixie), kernel `6.12.121+deb13-amd64`, x86_64 |
| CPU / RAM / Swap | 6コア / 約10 GiB / 511 MiB。ディスク 100 GiB（空き約70 GiB） |
| 実行ユーザー | `makoto` 1000:1000 |
| Podman | 5.4.2, rootless=true, crun 1.21, cgroup v2, netavark |
| Storage | overlay |
| subuid/subgid | `makoto:200000:65536`（管理者が当該環境向けに設定し `podman system migrate` 実施済み。旧環境の `231072` / UID `1002` は流用していない。`dnsmasq:100000:65536` と競合しない範囲） |
| pasta / slirp4netns | 導入済み（`/usr/bin/pasta`, `/usr/bin/slirp4netns`） |
| ホスト `ping_group_range` | `0 2147483647`（当該ホストの実効値。リグは変更しない） |
| Rust | 1.100.1（rustupで当該環境へ導入。`rust-toolchain.toml` 固定値、muslターゲット導入済み） |

rootless UID マッピング: container uid 65532 は host uid
`200000 + (65532-1) = 265531`。製品コンテナ pid 1 の `/proc/<pid>/status` 上
`Uid: 265531 …`、`CapPrm/CapEff/CapBnd=0`、`NoNewPrivs: 1`、`ReadonlyRootfs=true` を確認済み。

このホストは既存のメールサーバーと共存している。リグはホストの sysctl・
ルーティング・ファイアウォール・既存サービスを変更せず、ICMP試験の
`ping_group_range` はコンテナ netns 内のみに設定する。sudo・rootful Podman・
追加Capabilityは使用しない。

## ホスト前提（旧環境の記録・履歴として保持）

| 項目 | 値（実測） |
|---|---|
| ホスト | `rd-aristowork-com`, Ubuntu 24.04, kernel `7.0.0-1020-oracle`, amd64 |
| CPU / RAM / Swap | 2 vCPU / 約1 GiB / 2 GiB |
| 実行ユーザー | `makoto` 1002:1002 |
| Podman | 4.9.3, rootless=true, crun 1.14.1, cgroup v2, netavark 1.4.0 |
| Storage | Native OverlayFS |
| subuid/subgid | `231072:65536`（container 1 ↔ host 231072） |
| pasta / slirp4netns | 導入済み（passt / slirp4netns 1.2.1） |
| ホスト `ping_group_range` | `1002 1002`（**一時設定**。再起動等で変わる可能性があり、本リグは変更しない） |

rootless UID マッピングの要点: container uid 65532 は host uid
`231072 + (65532-1) = 296603` になる。製品イメージの pid 1 は
`/proc/<pid>/status` 上 `Uid: 296603 …` と観測される。

## 設定ディレクトリの渡し方（権限を緩めない方法）

ホスト所有（1002）の `0600` ファイルは container uid 65532 から読めない。
777/644 等への権限緩和は禁止されているため、リグは次を使う:

1. ホスト上で `init`（ダミー資格情報）で設定一式を生成する（dir 0700 / 秘密 0600）。
2. **公開証明書のみ**（`test-ca.crt`, `fullchain.pem`）をホスト可読な作業コピーへ取り出す。
3. `podman unshare chown -R 65532:65532 <configdir>` で所有権だけを
   マップ済み uid へ移す（モードは不変）。
4. 終了時は `podman unshare chown -R 0:0` で戻してから削除する。

`init` のコンテナ内実行も同じ考え方で、出力親ディレクトリだけを
65532 所有にし、生成物（0700/0600）は製品自身が作成する。

## ネットワーク・トポロジ

| 区分 | ネットワーク | 用途 | 外部依存 |
|---|---|---|---|
| smoke | pasta（既定） | 製品 serve + ホスト TLS クライアント | なし（ループバック公開） |
| network (1) | 名前付き bridge | echo サーバ + 独立クライアント（製品なし） | なし（決定的） |
| network (2) | `--network pasta` / `slirp4netns` 明示 | Alpine による TCP/HTTPS・DNS・ICMP・公開ポート | あり（初期確認のみ） |
| integration | 名前付き bridge（製品+echo 同居） | VPN 経由の外部 TCP/UDP/DNS、2端末間通信 | なし |
| icmp | pasta / slirp4netns 明示 + コンテナ内 sysctl | VPN 経由外部 ICMP Echo | あり（reply ケースのみ、較正プローブ付き） |

### コンテナ内 `ping_group_range` の実効値について

- 許可: `--sysctl 'net.ipv4.ping_group_range=65532 65532'` → 読戻し同値。
- 不許可: `--sysctl 'net.ipv4.ping_group_range=1 0'` を指定すると
  **読戻しは `65534 65534`** になる（範囲 `1 0` が空範囲として
  解釈され、実効的には uid 65532 を含まない）。リグは指定値ではなく
  読戻し値と Ping Socket の成否で判定する。
- 既定（sysctl なし）のコンテナ netns は `0 0`。

### Socket 生成可否と Echo Reply の区別

Phase F では同一 netns+sysctl 条件で Alpine の `ping` を較正プローブと
して先行実行する。Alpine が実 Reply を得られない条件では、製品の
無応答を FAIL ではなく BLOCKED として記録し、製品側は「擬似成功
Reply を出さないこと」のみを検証する。Alpine が Reply を得られる
条件では製品も得なければ FAIL とする。

## テスト用イメージ（製品とは厳格に分離）

| イメージ | digest（実測） | 用途 |
|---|---|---|
| `localhost/sstp-usernet:test` | `sha256:74faa7…a8e8e`（ID `cfe1e4ae…`） | 製品（scratch） |
| `docker.io/library/alpine:latest` | `sha256:694479…f78bc` | プローブ用 |
| `docker.io/library/python:3-alpine` | `sha256:b46dfd…5b4e3` | echo サーバ/クライアント |

`latest` タグは浮動するため、リグは起動時に digest をログに記録する。
定期回帰では digest の固定（`@sha256:…` 指定への切替）を推奨する。

## 実行上の制約（この環境）

- 並列実行はしない（RAM 約1 GiB）。Rust の再ビルドは既存成果物を優先し、
  `SSTP_BUILD=1` のときだけ `CARGO_BUILD_JOBS=1` でビルドする。
- `sstpc`+`pppd` 独立クライアントは TUN/`CAP_NET_ADMIN`/`/dev/ppp` を
  必要とするため rootless 非特権では実行できない（NOT RUN。
  `docs/oci-test-results.md` 参照）。代替としてネイティブ試験と同一の
  Rust スクリプトクライアント（`tests/common`）をコンテナ側製品に対して
  使用する。
- Kubernetes 実クラスタは未検証（BLOCKED）。Secret ディレクトリマウント
  相当のファイル置換はホスト検証で代替する。
