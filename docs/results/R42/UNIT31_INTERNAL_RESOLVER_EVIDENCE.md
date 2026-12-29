# R42 unit31: trusted internal resolver flow -> existing relay boundary (review 8171115602)

- Review: dot-review:v1 `8171115602` (report `8171092843`, unit30 accepted)
- 範囲: unit31 only. 実装は `src/tcp_bridge.rs`（feature `wstp`、デフォルト有効）。実 `serve` の `internal_resolver` は `None` のまま。
- 開始: worktree `/home/makoto/wstp-work/repo-r41`、branch `fix/r41-abnormal-close-reconnect`、HEAD `d250ee4`（unit30 完了・push済み・clean）。コード commit `29353c0`。
- 使用モデル: upstage/solar-mini-4-5:free（無料モデルのみ）。

## 1. 実装

- `InternalFlow`（private, cfg `wstp`）: 既存 `Flow` を包む薄い adapter。`AsyncRead`/`AsyncWrite` は `Flow` へ委譲し、`Debug` は id/epoch のみ（非機密）。コピー/キュー/中継ループは追加しない。`Flow` の寿命は bridge 依存（flow 自身が reservation を所有しない）。
- `InternalFlowResolver`（pub, cfg `wstp`）: `Arc<TcpRouterBridge>` と事前宣言した `SocketAddr`（内部 IPv4/port）を保持。`resolve` は cancel/deadline を確認し、ctx の addr/port が宣言先と一致しなければ `Err`（`PermissionDenied`、fail closed、外部フォールバックなし）。一致時は bridge の既存 `connect_internal` で**毎回新しい** Flow を1本生成し、`BoxedStream` として返す。キャッシュ/再利用なし。`EgressPolicy` は新規作成・改変せず、呼び出し側の既存ポリシーをそのまま使う（resolver 自身はポリシーを作らない）。principal/session_id/authz_generation による名前対応や新規認証はしない（bridge の所有が信頼境界）。
- テスト専用 `with_observer` は解決ごとの `(flow id, epoch)` を記録し、2接続が別 flow/同一 epoch であることを fixture で検証。`new` は本番経路で observer なし。
- 実 `serve` 配線なし（`internal_resolver: None` 維持）。新規ソケット/中継ループ/TCP stack/コピーキュー/新規ポリシー/認証/権限/既定値/ACL/認証方式の変更なし。

## 2. 対象試験（実コマンド、env.sh、toolchain 1.100.1、host debug、`29353c0`）

| 試験 | 実測 |
| --- | --- |
| `cargo test --locked -p sstp-usernet --lib unit31` ×3 | 1 passed / 0 failed / 290 filtered、約2.61-2.62s（3/3 安定） |
| `cargo test --locked -p sstp-usernet --lib` | 289 passed / 0 failed / 2 ignored（既存288 + 新1） |
| `cargo clippy --locked --all-targets -- -D warnings` | exit 0、警告なし |
| `cargo fmt --all -- --check` | clean |
| `cargo check --locked -p sstp-usernet --no-default-features` | exit 0（cfg gating） |

fixture（ローカルメモリ端末、外部I/Oなし）:

- A = active `TcpRouterBridge`（予約/登録/gate は reservation 由来）、B = passive echo peer（通常2予約）。許可先 B:12345 のみ。
- resolver 経由で `connect_egress_with_internal` → BoxedStream → `relay_bidirectional(client duplex, upstream)` を2本。A の同一 stack/epoch から別 flow 2本、payload は区別可能（PAIR-1 / PAIR-2 / PAIR-2-AFTER）でバイト一致。
- 片側終了: pair1 の client が shutdown → client 側で read EOF=0 を実際に読む → relay1 終了 → pair2 継続。両 relay join。
- 非許可 8.8.8.8:53 は resolver Err（外部フォールバックなし）。
- 後始末: resolver Arc 解放後 A shutdown all_clean、登録/IPAM 解放、B の input/output/accept/echo 2 本すべて NormalExited、登録/IPAM 解放。

未達/未測定（PASSに含めない）:

- 実 WSTP inner-TLS/relay 配線、`serve` の `internal_resolver` 実配線、実 SSTP/PPP/認証/ACL/実ネットワーク/TUN/VTEP/負荷/異常系/fuzz/musl 再ビルド。
- fixture の principal/session/authz はテスト専用で実 WSTP 認証合格ではない。実 server の向き（client/upstream）と identity mapping/認可は未達。
- unit30 の同一試験の繰り返しはしない（lib全体に含まれる）。full workspace/musl/大規模反復/異常入力/fuzz/実外部接続/権限/既定値変更は対象外。

## 3. 報告書形式/秘密/投稿

- 秘密/PEM/NTハッシュ/認証情報/生ログ全文は含まない。
- 投稿: `gh pr comment 2 --repo nohara-makoto/nohara-notebook --body-file <本ファイル>` を1回のみ。投稿後に先頭2行・実ID・本文一致と新規コメントIDを確認。安全制限で拒否された場合は再試行/別経路/回避をせず、承認待ちとして終了（本ファイルは保全）。