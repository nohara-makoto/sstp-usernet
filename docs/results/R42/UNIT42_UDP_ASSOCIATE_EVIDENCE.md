# R42 unit42 — SOCKS5 UDP ASSOCIATE on the common owner (memory fixture)

- 対象: review 8211424417（report 8211403836 の CONTINUE）。unit41 (865769d) の部分受理確認と、common owner の既存 UDP 関連付けを SOCKS5 UDP ASSOCIATE の通常プロトコル境界へ接続する unit42。
- 状態: 実装/試験 commit `28d77c787f331cf26d4d7c632884e9f8f05d142e`（parent `1dc2d069dbd8c6cb55aeeebca43fca5e848b5a86`）、push 済み、HEAD == origin、worktree clean。
- 範囲: メモリ内の trusted fixture のみ。実 UDP listener/OS UDP/SOCKS5 UDP ASSOCIATE socket/実OCI/SSTP/PPP/外部/TUN/VXLAN/負荷/異常/fuzz は未実施。

## 1. 実装（製品コンポーネント、listener 配線なし）

`src/socks5_internal.rs`:

- `UdpAssociateTransportFactory` / `UdpAssociateTransport` / `UdpAssociateSupport`: 呼び出し側が明示的に供給する信頼済み datagram transport。`server_addr()` は ASSOCIATE 応答の BND であり、実 UDP socket/本番待受ではない。relay 自身は socket を開かない。
- `InternalSocks5CommonOwner::with_udp_associate`: タスク開始前にのみ設定可能。未設定/単独 `InternalSocks5Entry` の UDP ASSOCIATE は従来どおり 0x07。
- `serve_udp_associate`: CMD 0x03 のみ。要求 ADDR/PORT はクライアント UDP 送信元の情報として扱い、IPv4 かつ `src_ip == binding.ip`、port != 0 を要求（不一致/IPv6/port 0 は 0x07）。admission permit は control 寿命で保持。成功応答は注入 transport の BND を返す。
- `UdpAssociateRelay`: control TCP の EOF で終了し、その control が作った per-destination の `InternalUdpOwnerHandle` のみ shutdown。共有 owner/registration/IPAM は他 control/TCP CONNECT 用に残す。各 datagram は RFC 1928 §7 の 10 バイトヘッダー（RSV 2/FRAG 1/ATYP 1 + ADDR + PORT）と DATA を分離して解析し、FRAG != 0/非IPv4/port 0/1372 超は破棄。宛先は owner の UDP 許可リストと既存 `EgressPolicy`、client IP 除外を毎回再確認。宛先ごとに 1 関連付け、local port は 40100 から有限に割当（失敗時はエラーで fail closed）。応答は宛先 IP/port を BND に含む UDP reply へ。
- 制御 TCP の 1 バイト読みは「1 ASSOCIATE 接続＝1 コマンド」の契約に合わせ、EOF/追加バイト/エラーで終了し関連付けを回収。TCP CONNECT と UDP ASSOCIATE は同じ owner/同じ仮想 IP/sid を共有し、admission/task 予算（`max_flows+1`）も共有。
- 新規の OS socket/待受/認証/issuer/ACL/外部 fallback/既定値変更なし。UDP ASSOCIATE は `InternalSocks5CommonOwner` のアダプタでのみ有効。standalone TCP-only API の 0x07 は維持。

## 2. 試験（実コマンド、host debug、toolchain 1.100.1）

`unit42_udp_associate_control_and_data_on_common_owner`（`src/tcp_bridge.rs`, `cfg(wstp)`）:

1. A=owner（reservation u1）/ B_tcp/B_udp=echo peers（u2/u3）のメモリ内 fixture。
2. UDP ASSOCIATE control #1 → BND は注入 transport の `a_ip:40000`（実 socket ではない）。
3. B_udp:12345 と :12346 へ `assoc-1`/`assoc-2` を送信し、各 reply の REP=0、BND=宛先、payload 一致、owner の UDP 関連付け 1→2、送信元 A_ip/宛先/port/payload を観測。
4. 同一 owner で TCP CONNECT #1 が UDP 制御と並存し、双方向データ一致。
5. UDP control #1 の TCP EOF でその 2 関連付けだけ解放（owner の UDP 関連付け 0）、TCP #1 は継続。UDP control #2 で :12345 に `assoc-3` が通り、関連付け 1、control EOF で解放、TCP #1 継続。
6. TCP #1 を close し、3 タスク（TCP #1/UDP control #1/#2）が正常終了することを確認後、owner shutdown。`all_clean`/`all_ok`、spawned/completed_ok=3、io_errors/panicked/timed_out_aborted=0、shutdown 時の UDP 関連付け 0/removed 0、A の router entry/IPAM 解放、B の TCP/UDP 登録と peer 登録維持。
7. 修正: UDP reply ヘッダーは REP/RSV/ATYP の 3 バイト（ADDR は offset 3）。テストパーサの offset 4 バイト前提を 3 バイトに修正。relay/test の debug 出力を削除。clippy の `io::Error::other`/`HashMap::entry` 指摘を修正。

実測:

| 試験 | 実測 |
| --- | --- |
| `cargo test --locked --lib unit4` | 4/4 PASS（unit40、unit41 ×2、unit42） |
| `cargo test --locked --lib` | 312 passed / 0 failed / 2 ignored（311 + unit42） |
| `cargo clippy --locked --all-targets -- -D warnings` | exit 0 |
| `cargo fmt --all -- --check` | exit 0 |
| `cargo check --locked --workspace --all-targets` | exit 0 |
| `cargo build --locked --release` | exit 0 |

unit41 部分受理（A）: remote HEAD `1dc2d06...` == origin、`865769d` は 6 ファイル（`docs/V0_2_0_RELEASE_TRACKER.md`, `docs/results/R42/UNIT41_COMMON_SOCKS5_EVIDENCE.md`, `src/common_owner.rs`, `src/socks5_internal.rs`, `src/tcp_bridge.rs`, `src/udp_owner.rs`）、parent `1cdcf24`。`unit41` 2/2 PASS、MTU は 576/1200/1400/1401/1500 で effective = min(config, 1400)。TCP 側 MTU 1400 以下、UDP/registration MRU 1400 固定の契約を維持。

## 3. 未達/未測定（PASS に含めない）

- 実 UDP listener/実 OS UDP/SOCKS5 UDP ASSOCIATE の実 socket/実OCI/SSTP/PPP/実端末/VXLAN/外部 OS UDP/NAT/GW/DNS fallback/負荷/異常/kill/fuzz/musl 再ビルド/実クラスタ/物理/独立性能は未実施。実通信の認証 scope は未解決で、no-auth fixture を本番認証根拠にしない。
- 制御 TCP 上の追加コマンド/不正 datagram の細かい RFC 適合（複数コマンド、FRAG 非ゼロ、過大 frame の破棄方針）は fixture の正常境界のみ。`0x07` の BIND/未対応項目は既存維持。
- 報告書式/秘密: 秘密/PEM/NT ハッシュ/認証情報/生ログ全文は含まない。PR #1/merge/tag/release/public 化に非接触。