# U1 第1単位: 登録インターフェースへの入口種別・所有者メタデータ (review 8124526253)

対象: dot-review report=8124510791 に対する CONTINUE 8124526253。
branch `fix/r41-abnormal-close-reconnect`、base f7da52a。

## スコープ (指示どおり)

- 既存ルーター登録 (`Router::register`) と通常の端末ライフサイクルの共通インターフェース整理として、
  入口種別と既存所有者を内部メタデータで表現する最小実装。
- 従来動作は無変更。新しい入口の外部公開・接続は行わない。既存の認証・所有権チェック・
  経路判定・アクセス制御は1行も変更しない。所有者の元は既存の信頼済みセッション情報
  (認証済み `Reservation.username`) のみ。
- 不要な抽象化・依存追加なし (enum 1つ + 構造体 1つ + アクセサ、依存0件追加)。

## 実装内容

1. `src/router.rs` に `EntryKind` (現在は `Ppp` のみ) と `EntryMeta { kind, owner }` を追加。
   メタデータは記録専用で、経路判定・所有権・ACLのいずれの決定にも参照されない (doc comment に明記)。
2. `Endpoint` に `meta` フィールドを追加。`Router::register` のシグネチャに第7引数 `meta: EntryMeta`
   を追加 (`new_with_gateway` と同じ `#[allow(clippy::too_many_arguments)]` 適用)。
3. `Router::entry(sid) -> Option<(Ipv4Addr, EntryMeta)>` を追加 (内部観測・試験用アクセサ)。
4. `src/serve.rs` の実経路呼び出し (PPP入口) は
   `EntryMeta::new(EntryKind::Ppp, user.clone())` を渡す。`user` は既存の
   `reservation.username.clone()` (認証済みアカウント) であり、新しい信頼源を作らない。
5. 既存39箇所のテスト `register` 呼び出しに `meta("t")` を機械的に追加 (挙動変更なし)。

## 挙動無変更の差分上確認

- `git diff` の削除行は、router.rs では doc comment 2行とテストの `register` 呼び出し整形のみ。
  `route()` / `deliver()` / `deliver_to_session()` / `SessionGate` / anti-spoof / ACL / 世代管理の
  ロジック行は一切削除・変更なし。
- serve.rs の削除行はコメント1行のみ。

## 実測 (2026-12-28, env.sh 適用、toolchain 1.100.1)

新規単体fixture `router::tests::entry_meta_normal_lifecycle_two_endpoints`
(2端末の通常登録→双方向の通常IPv4交換→通常解放。データと宛先は個別に観測、
 受信awaitはすべて2秒の有限期限。異常入力・詐称入力は本fixtureには含めない):

| コマンド | 実測 |
|---|---|
| `cargo test --locked -p sstp-usernet --lib entry_meta_normal_lifecycle_two_endpoints` (3回連続) | 3/3 PASS (各 0.00s, exit 0) |
| `cargo test --locked -p sstp-usernet --lib` | 205 passed / 0 failed / 2 ignored (11.93s, exit 0) |
| `cargo test --locked -p sstp-usernet --test router_integration two_sessions_internal_ipv4` (該当PPP回帰1件) | 1/1 PASS (0.72s, exit 0) — 実TLS/SSTP/PPPで新シグネチャ登録を通過 |
| `cargo test --locked -p sstp-usernet --test router_integration` (対象全体) | 1/1 PASS (0.71s, exit 0) |
| `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` | exit 0 |
| `cargo clippy --locked -p sstp-usernet --lib -- -D warnings` | exit 101 — **ベースライン f7da52a でも同一失敗** (wstp-experimental lib の type_complexity 2件、依存経由のfeature差で本ラウンドと無関係)。追加の `--no-deps` で対象crateは clean |
| `rustfmt --edition 2021 --check src/router.rs src/serve.rs` | exit 0 |

## 未達・未測定

- U1受入条件のうち「禁止宛先への転送拒否」「切断後IP再利用」「旧世代応答の破棄」の自動試験は
  本ラウンドの指示により実施していない (通常系のみ)。U1全体としては未完了。
- `EntryKind` は `Ppp` のみ。WSTP/SOCKS5入口の実接続・外部公開は行っていない (U2/U3と区別)。
- メタデータを参照するポリシー (入口別制限など) は未実装。所有権チェック・経路判定への影響はゼロ。
- gateway_relay (wstp-experimental) は本ラウンドの対象コード外。sstp-usernetの全lib試験と
  router_integrationで回帰済み。`cargo check -p sstp-usernet --features fault-injection` は
  exit 0 を確認したが、feature付きの試験実行までは本ラウンドは実施していない。

## 次の通常機能実装単位 (提案)

U1残要件の通常系拡張: (a) 禁止宛先 (client_to_client=false) の2端末fixture、
(b) 切断後IP再利用と旧セッション応答破棄の通常手順による観測。
U2 (WSTP実コネクター接続) は別単位・別判断。
