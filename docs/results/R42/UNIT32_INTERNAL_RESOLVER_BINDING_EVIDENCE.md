# R42 unit32: internal resolver policy/binding binding (review 8171712526)

- Review: dot-review:v1 `8171712526` (report `8171690707`, unit31 accepted, unit32 requested)
- 範囲: unit32 only. 実装は `src/tcp_bridge.rs`（core struct + cfg `wstp` resolver）、`wstp/src/relay.rs`（`ResolverContext`/`SessionBinding`）、`wstp/src/server.rs`（unbound binding、`internal_resolver=None` 維持）、`wstp/tests/acl_deny_over_allow.rs`（新規 context フィールドへの更新）。実 `serve` の `internal_resolver` は `None` のまま。
- 開始: worktree `/home/makoto/wstp-work/repo-r41`、branch `fix/r41-abnormal-close-reconnect`、HEAD `5946d5b`（unit31 完了・push済み・clean）。コード commit `1ff65e1`。doc commit は実施後。
- 使用モデル: upstage/solar-mini-4-5:free（無料モデルのみ）。

## 1. 実装

- `ReservationBinding`（core, `src/tcp_bridge.rs`）: `TcpRouterBridge::spawn` が `Reservation` から reservation id / IPAM generation / owner / IP を不変スナップショットとして保持。`Reservation` の公開可変 `username`/`ip` を所有権判断に使わない。`reservation_binding()` は cfg `wstp` の内部 resolver 専用。
- `SessionBinding`（`wstp/src/relay.rs`）: 接続ごとの明示的関連。WSTP CONNECT sid (`wstp_session_id`)、principal、authz_generation と、IPAM reservation id/generation、spawn 時の owner/IP を分離して保持。WSTP sid と IPAM id/generation を等式で結び付けない。`SessionBinding::unbound()` は fail-closed プレースホルダ。
- `ResolverContext` に `policy: EgressPolicy`（呼び出し側の承認済みポリシーをそのまま）と `binding: SessionBinding`（接続ごとの明示的関連）を追加。resolver はこれらを再利用/照合し、新規作成・拡張しない。
- `InternalFlowResolver::resolve`（cfg `wstp`）は、宛先が事前宣言の IPv4/port と一致し、次をすべて満たす場合のみ `bridge.connect_internal` を1本呼ぶ:
  1. binding の reservation id/generation/owner/IP が bridge の spawn 時 `ReservationBinding` と一致（live `Reservation` の可変フィールドではない）。
  2. binding の WSTP sid/principal/authz_generation が context の接続時値と一致。
  3. `ctx.policy.is_allowed(target)`（既存の policy 判定を再利用）。
  いずれかの不一致は `PermissionDenied` で、外部フォールバックなし。共有 bridge の2接続はそれぞれ別の binding で照合する。WSTP sid=CONNECT と IPAM generation は混同しない。
- 実 `serve` は `internal_resolver=None` のまま。context には `SessionBinding::unbound()` と `eff_policy.clone()` を渡す。resolver が将来有効化されても unbound binding は拒否され、外部パスは resolver 未相談のため不変。ACL 回帰テストの context も `policy` + `SessionBinding::unbound()` に更新（resolver なしの外部パス）。
- 新規ソケット/中継ループ/コピーキュー/TCP stack/新規ポリシー/認証/権限/既定値/ACL/認証方式の変更なし。`ReservationBinding` の core フィールドは no-default-features で dead code にならないよう cfg/allow を付与。

## 2. 対象試験（実コマンド、env.sh、toolchain 1.100.1、host debug、`1ff65e1`）

| 試験 | 実測 |
| --- | --- |
| `cargo test --locked -p sstp-usernet --lib unit31` ×3 | 1 passed / 0 failed / 291 filtered、2.61-2.62s（3/3 安定） |
| `cargo test --locked -p sstp-usernet --lib unit32` ×3 | 1 passed / 0 failed / 291 filtered、4.00-4.01s（3/3 安定） |
| `cargo test --locked -p sstp-usernet --lib` | 290 passed / 0 failed / 2 ignored（既存288 + unit31/unit32 の2） |
| `cargo test --locked -p wstp-experimental --test acl_deny_over_allow` | 2 passed / 0 failed |
| `cargo clippy --locked --all-targets -- -D warnings` | exit 0、警告なし |
| `cargo fmt --all -- --check` | clean |
| `cargo check --locked -p sstp-usernet --no-default-features` | exit 0 |
| `cargo test --locked -p sstp-usernet --no-default-features --lib --no-run` | exit 0、wstp 限定 fixture は cfg で除去され警告なし |

fixture（ローカルメモリ端末、外部I/Oなし）:

- unit31: A = active `TcpRouterBridge`（予約/登録/gate は reservation 由来）、B = passive echo peer（通常2予約）。許可先 B:12345 のみ（test-only explicit /32、`allow_public=false`）。resolver は共有するが、2接続はそれぞれ別の `SessionBinding`（同じ reservation id/generation/owner/IP、WSTP sid は `sid`/`sid+1`）で `connect_egress_with_internal` → `BoxedStream` → `relay_bidirectional` へ。payload は PAIR-1 / PAIR-2 / PAIR-2-AFTER でバイト一致、片側EOF後の client 側 EOF=0 と他方継続、両 relay join、A/B の登録/IPAM 正常回収。
- unit32: A のみ（受理前に失敗するため passive peer 不要）。policy deny、owner mismatch、reservation id mismatch、WSTP sid mismatch、authz generation mismatch、非事前宣言の 8.8.8.8:53（policy 側で許可）をすべて connect 前に Err 化し、`observed` が0件（flow 未生成）であることを確認。最後に A を shutdown all_clean、登録/IPAM 解放。
- 両 fixture とも実 WSTP 認証/サーバー配線ではない。principal/session/authz の生成はテスト専用。

未達/未測定（PASS に含めない）:

- 実 WSTP inner-TLS/relay 配線、`serve` の `internal_resolver` 実配線（None のまま）、実 SSTP/PPP/認証/ACL/実ネットワーク/TUN/VTEP/負荷/異常系/fuzz/musl 再ビルド。
- fixture の principal/session/authz はテスト専用で実 WSTP 認証合格ではない。実 server の向き（client/upstream）と identity mapping/認可は未達。
- unit30 の同一試験の繰り返しはしない（lib 全体に含まれる）。full workspace/musl/大規模反復/異常入力/fuzz/実外部接続/権限/既定値変更は対象外。

## 3. 報告書形式/秘密/投稿

- 秘密/PEM/NTハッシュ/認証情報/生ログ全文は含まない。
- 投稿: `gh pr comment 2 --repo nohara-makoto/nohara-notebook --body-file <本ファイル>` を1回のみ。投稿後に先頭2行・実ID・本文一致と新規コメントIDを確認。安全制限で拒否された場合は再試行/別経路/回避をせず、承認待ちとして終了（本ファイルは保全）。