# R42 unit43 — RFC 1928 §7 UDP wire, drop-on-deny, close-guarded attach_udp (memory fixture)

- 対象: review 8215012317（report 8214984432 の CONTINUE）。unit42 の部分受理（28d77c7 / c4b6a67）を受け、UDP wire format を独立した規格値に合わせ、非許可転送の UDP 応答送出を廃止し、direct `attach_udp` の close 契約を `spawn` と同一に修正。
- 状態: code `e7175f2263c4911e2227e297d879f4dfcc4512c2`（parent `c4b6a671d3a9ef0c3a8255ac7878625377391b6c`）、push 済み、HEAD == origin、worktree clean（実施後に確認）。docs/tracker は同一 run で追記。
- 範囲: メモリ内の trusted fixture のみ。実 UDP listener/OS UDP/SOCKS5 UDP ASSOCIATE socket/実OCI/SSTP/PPP/外部/TUN/VXLAN/負荷/異常/fuzz は未実施。host release build は実施、musl 再ビルドは未実施。

## 1. 実装（製品コンポーネント、listener 配線なし）

`src/socks5_internal.rs`:

- `udp_reply_frame`: 4 バイト prefix（RSV 2=0 / FRAG 1=0 / ATYP 1=1）+ IPv4 4 + PORT 2 + DATA の 10 バイトヘッダーに修正。3 バイト prefix（`[00,00,01]`）を削除。UDP datagram に REP/BND はない（TCP ASSOCIATE の応答フレームとは別）。
- 拒否時: `udp_error_reply` と `send_reply` を削除し、RFC 1928 §7 に従い UDP 応答を送らず破棄（fail closed）。TCP ASSOCIATE の応答は別フレームのまま。
- ドキュメントコメントを UDP datagram 形式（REP/BND なし、送信元は受信 datagram のアドレス/ポート）に訂正。
- `InternalSocks5CommonOwner::attach_udp`: `shared.closed` を確認して拒否（`spawn` と同一 admission 契約）。`close` は既存 assoc に影響せず、`shutdown` で 1 回だけ回収。

`src/tcp_bridge.rs`（テストヘルパー/テスト）:

- `parse_udp_reply`: 4 バイト prefix（`00 00 00 01`）/ offset 4 ADDR / offset 8 PORT / offset 10 DATA に修正し、REP を返さない（戻り値 `(SocketAddr, Vec<u8>)`）。
- `unit42` の 3 応答に、full 10 バイト + payload の長さ、`00 00 00 01` prefix、宛先 src、payload の明示 assert を追加。
- 固定 literal テスト `udp_wire_tests::udp_reply_frame_matches_rfc1928_section7`（192.0.2.20:5353 / `"hello"`、期待値は encoder から生成せず手書き）。
- `unit43_attach_udp_after_close_is_refused`: close 前 attach/echo → close 後の attach/spawn（`EntrySpawnError::Closed`）拒否 → 既存 assoc の close 後も echo → shutdown で `associations_before=1`/`removed=1`、A entry/IPAM 解放、B UDP/TCP 維持、`all_clean`/`all_ok`。

## 2. RED → GREEN

RED（修正前、`cargo test --locked --lib udp_wire_tests`）:

```
left:  [0, 0, 1, 192, 0, 2, 20, 20, 233, 104, 101, 108, 108, 111]
right: [0, 0, 0, 1, 192, 0, 2, 20, 20, 233, 104, 101, 108, 108, 111]
```

9 バイト（3 バイト prefix + ADDR/PORT/DATA） vs 10 バイト（4 バイト prefix + ...）。GREEN 後、literal テスト PASS。

## 3. 試験（実コマンド、host debug、toolchain 1.100.1）

| 試験 | 実測 |
| --- | --- |
| `cargo test --locked --lib unit4` | 4/4 PASS（unit40、unit41 ×2、unit42） |
| `cargo test --locked --lib` | 314 passed / 0 failed / 2 ignored（312 + wire + unit43）、×3 連続（約17.1 s/run） |
| `cargo clippy --locked --all-targets -- -D warnings` | exit 0 |
| `rustfmt --edition 2021 --check src/socks5_internal.rs src/tcp_bridge.rs` | exit 0（変更後） |
| `cargo check --locked --workspace --all-targets` | exit 0（既存の test-target 警告のみ、変更外） |
| `cargo build --locked --release` | exit 0（host gnu、musl ではない） |

`unit43` の close 契約: 既存 assoc は close 後も send/echo 成功、close 後の attach_udp は Err、close 後の spawn は `EntrySpawnError::Closed`、shutdown で既存 assoc を 1 回だけ回収（before 1/removed 1、A 解放、B 維持、clean/ok）。

## 4. 未達/未測定（PASS に含めない）

- 実 UDP listener/実 OS UDP/SOCKS5 UDP ASSOCIATE の実 socket/実OCI/SSTP/PPP/実端末/VXLAN/外部 OS UDP/NAT/GW/DNS fallback/負荷/異常/kill/fuzz/musl 再ビルド/実クラスタ/物理/独立性能は未実施。実通信の認証 scope は未解決で、no-auth fixture を本番認証根拠にしない。
- **次 unit の通常機能課題（明記）**: `UdpAssociateRelay::run` は datagram ごとに同期的に `recv_reply` を 5 秒待ち、応答がない通常 UDP で control を終了する。また同一 flow から複数 datagram を受ける一般 UDP を扱えない（要求/応答 1:1 前提）。UDP は 1:1 を前提としないため、送信と独立した受信/返信処理、control EOF の観測を分離する最小設計が次 unit。wire 修正を先行して commit/push した。
- 既存の許可条件は緩めていない（許可リスト＋EgressPolicy＋client IP 除外＋非ゼロ port/FRAG/1372 超の破棄を維持）。新規依存/ソケット/待受/認証/issuer/ACL/既定値/ホスト設定の変更なし。
- 報告書式/秘密: 秘密/PEM/NT ハッシュ/認証情報/生ログ全文は含まない。PR #1/merge/tag/release/public 化に非接触。
- 投稿: `/home/makoto/.hermes/cache/scratch/hermes-report-r42-8215012317.md`、1 行目 `<!-- hermes-report:v1 -->`、2 行目 `review=8215012317`。`gh pr comment 2 --repo nohara-makoto/nohara-notebook --body-file <file>` を 1 回のみ。投稿後に先頭2行・実ID・本文一致・投稿成功を確認。安全制限で拒否されたら再試行/別経路/回避をせず、本ファイルを保全して承認待ちとして終了。
