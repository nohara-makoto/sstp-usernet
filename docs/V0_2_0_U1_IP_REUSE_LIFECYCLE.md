# U1 第2単位 — 通常終了→解放済みIP再利用ライフサイクル + `Router::register` 呼び出し元記録

- review: 8124951157 (dot-review report=8124934517 への CONTINUE)
- 対象: branch `fix/r41-abnormal-close-reconnect`、HEAD は本ファイルと同一コミット
- 前単位: docs/V0_2_0_U1_ENTRY_META.md (review 8124526253)

## 1. `Router::register` 呼び出し元の範囲と公開API約束の有無

8e0ae2c で `register` は第7引数 `EntryMeta` を取るようになった。呼び出し元の全範囲
（`grep -rn "\.register(" src/ tests/ wstp/ client/ --include="*.rs"`）:

| 呼び出し元 | 範囲 | 影響 |
| --- | --- | --- |
| `src/serve.rs:1179` | 本体の唯一の実経路（PPP セッション登録）。認証済み `reservation.username` を owner として渡す | 8e0ae2c で更新済み |
| `src/router.rs` 内 `mod tests`（約40箇所） | クレート内 unit test | 8e0ae2c で機械的に引数追加済み |
| `tests/`（統合試験） | `register` 直接呼び出しなし。`tests/router_integration.rs` は実 serve を通り登録される | 影響なし |
| `client/`（sstp-client、lib を path dependency で使用） | 使用モジュールは `sstp` / `ppp` / `auth` / `crypto_binding` / `mschapv2` / `init` のみ。`router` は未使用（grep で確認） | 影響なし |
| `wstp/` | `sstp-usernet` に依存しない独立 crate（AGENTS.md 16章・lib.rs 明言） | 影響なし |

公開API約束の有無: `sstp-usernet` は crates.io 未公開の私的アプリケーションで、
lib (`sstp_usernet`) の消費者は自バイナリ・`tests/`・`client/` のみ。semver や
安定公開APIの約束は存在しない（README にも lib API 文書なし）。よって引数増加は
クレート外に影響していない。`pub` は crate 内可視性の都合である。

owner 情報の露出: `EntryMeta`/owner はプロセス内記録専用。log 出力・シリアライズ・
通信線上送出は存在しない（`src/serve.rs` は登録時に渡すのみ）。アクセサ
`Router::entry(sid)` は in-process の内観用で、ネットワーク面は持たない。本ラウンドで
新たな外部露出は追加していない。

## 2. U1 第2単位: 通常解放→解放済みIPの別端末再利用 fixture

新規 unit test `router::tests::entry_release_then_same_ip_reuse_normal_lifecycle`
（src/router.rs、本コミット）。**製品コード変更なし（テスト追加のみ）**。通常系のみで、
詐称・異常入力・旧応答注入は含まない。監視項目と実測:

1. **通常登録**: A(sid=1, ip X, owner alice) / B(sid=2, ip Y, owner bob) を既存
   `register` で登録。
2. **登録表の状態**: `lookup_sid(X)==Some(1)`。A が X を保持する間、既存の
   duplicate-IP 保護が X への別登録を拒否（`register(..., X, ...)` → Err）。
   既存機構の通常状態観察であり新実装ではない。
3. **通常データの現受信者**: B→X の通常 IPv4/UDP が A のチャネルへ配送
   （2秒の有限期限、dst=X・payload `u1-before` 一致を個別 assert）。
   **訂正 (review 8125230185)**: 初版は「checksum ok を個別 assert」と記載したが、
   本 fixture の明示的な assert は dst と payload のみであり checksum 検証 assert は
  存在しない。実際に確認した範囲（dst・payload・有限期限）に限定して訂正する。
4. **通常解放**: A の `Registration` guard drop で `entry(1)==None`・
   `lookup_sid(X)==None`、かつ A の配送チャネルが閉鎖（sender が entry と共に破棄）。
   データ経路と分けて観測。
5. **解放済みIPの再利用**: 別端末 C(sid=3, owner carol) が**同一 IP X** を既存
   `register` で再取得成功。`entry(3)==(X, Ppp/carol)`・`lookup_sid(X)==Some(3)`
   （新登録のメタデータを個別判定）。
6. **現受信者の切替**: 同じ宛先 X への B→X 通常データが C のチャネルへ配送
   （payload `u1-after`）。旧 A のチャネルは閉鎖済みで、C にのみ届く。
7. **通常解放で終了**: C・B の guard drop で登録表が空。

### 実測（env.sh 適用、toolchain 1.100.1）

| 試験 | 実測 |
| --- | --- |
| 新規 fixture（最終コードで3回連続） | **3/3 PASS**（各 0.00s, exit 0） |
| `cargo test --locked -p sstp-usernet --lib`（全体） | **206 passed / 0 failed / 2 ignored**（12.0s, exit 0。前回 205 から +1） |
| `cargo test --locked -p sstp-usernet --test router_integration`（実TLS/SSTP/PPP 回帰・1回） | **1/1 PASS**（2.0s, exit 0） |
| `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` | exit 0 |
| `rustfmt --edition 2021 --check src/router.rs` | clean |
| `cargo check --locked -p sstp-usernet --features fault-injection` | exit 0（試験実行は本ラウンド指示対象外のため未実施） |

本 fixture が証明する範囲: メモリ内エンドポイントの通常登録表ライフサイクルと
データ配送の切替まで。PPP 入口を通る実セッションでのIP再利用（動的プール再割当）、
旧セッションの in-flight フレーム混入なしの保証、WSTP/SOCKS5 入口は証明外。

## 3. 既存の通常の無効化設定の文書・実装対応（確認のみ、拡張なし）

- `network.client_to_client = false`: 設定 `src/config.rs:322`（既定 true: :169、
  生成例 :1296）→ serve.rs:686 で Router へ素通し → `src/router.rs:442` の一点分類で
  端末間通信を Dropped（外部NATへ漏れない）。既存 unit test
  `client_to_client_disabled_drops`（router.rs:1067）あり。本ラウンドで変更なし。
- `users.toml` のユーザー無効化: `enabled=false` と WSTP エイリアス `disabled=true` の
  実効値は `enabled && !disabled`（src/users.rs:102、unit test `effective_enabled_matrix`
  :540）。SSTP 認可は `UsersFile::sstp_authorized`（users.rs:110）が実効値を必須とし
  fail-closed。未知/無効ユーザーは dummy Argon2id で同一計算量（auth.rs:163、
  `DUMMY_ARGON2ID_PHC`）。本ラウンドで許可範囲の拡張は行っていない。

## 4. U2 に向けた共通データ面境界の整理（設計メモ、実装ではない）

U2（WSTP↔仮想IP接続）で再利用する既存部品と境界:

- **登録境界**: 入口は `Router::register(sid, ip, recv_mru, inbound_mru, tx, gate, meta)`
  に集約。WSTP 側のコネクターも (a) 認証・許可済みの所有者名を `EntryMeta` に、
  (b) `SessionGate`（ready 遷移と無効化は既存 session.rs の世代管理）、(c) 配送先用
  `mpsc::Sender<Vec<u8>>`（PPP フレーム形式 `0x0021 + IPv4`）を渡す。既存 PPP 呼び出し
  （serve.rs:1179）と同一契約で、`route()` / `deliver()` / anti-spoof / ACL は入口の
  種別を区別せずそのまま再利用できる（第1単位でメタデータは判定不参照を確認済み）。
- **MRU 境界**: `recv_mru`/`inbound_mru` は `SSTP_MAX_IPV4` (=4089) で cap。WSTP 側も
  同一上限を使う限り追加検証は不要。
- **未解決の設計判断（U2 着手前に所有者/review で決める）**: WSTP セッションへの
  仮想IP割当方法（IPAM のpool予約をPPPと共有するか）、WSTP→内部宛てのフレーム形式、
  `EntryKind` への新種別追加のタイミング。本節は整理であり U2 実装完了ではない。

## 5. 未達・未測定（完了扱いしない）

- U1 受入条件のうち「禁止宛先への転送拒否の 2 端末 fixture」「旧セッション応答破棄
  （世代混入なし）」の自動試験は未実施のまま（本ラウンド指示は通常系のみ）。
  本ラウンドで「切断後IP再利用」は通常系として実測済み。
- 実 PPP セッションでの動的IP再割当（IPAM 側）は本 fixture の証明外。
- U2/U3/U5 NOT RUN、内部 L2 未実装（必須要件）。
- 既知の standing NOT PASS（クライアント起点正常EOF両transport、no-Yamux 64MiB終端SHA
  不一致、Yamux分離、fuzz_smoke E0433）は不変。
