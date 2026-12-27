# V0.2.0 U3 調査: 既存SOCKS5・仮想GW・外部NAT部品の対応づけと基線確認 (2026-12-28, review 8127281775)

対象: dot-review report=8127260668 に対する CONTINUE 8127281775 の指示 (2)(1)(3)。
branch `fix/r41-abnormal-close-reconnect`、HEAD `94c3536` (94c3536b94b0126c24d3479ed2bf80a2d278d007)。
本書は U3 の**調査と既存部品の基線実測**であり、U3 統合の完了ではない。
受入条件の規範は [V0_2_0_USERNET_INTEGRATION.md](V0_2_0_USERNET_INTEGRATION.md) §4/§5。

## 1. U3 受入条件と既存部品の対応表

U3 出口条件: 「Charlie の発信・応答、複数 CONNECT、GW 許可と拒否、外部アクセス無効時の分離」。

| U3 要素 | 既存部品 (実在) | 実測・試験 | 区分 |
| --- | --- | --- | --- |
| SOCKS5 front (E1, クライアント側入口) | `wstp/src/socks5.rs` — loopback限定・CONNECT専用・no-auth・1フロー=1 inner-TLSセッション (`SessionFactory` で生成)。UDP ASSOCIATE/BIND・非CONNECTはfail-closedでエラー応答 | `wstp/tests/socks5_relay.rs` 3試験 (ローカル in-process echo、外部接続なし)。本ラウンド基線再実測は §2 | **利用可能** (ただしクライアント実装側の入口。仮想ネットワーク側の入口ではない) |
| GW 許可/拒否 (WSTP relay 側) | `wstp/src/relay.rs` `EgressPolicy`/`AllowList` + `handle_stream()` — CONNECT 宛先許可判定、拒否時はSOCKS5エラー応答。`handle_stream_with_gateway()` は GatewayConfig による許可ポート制 | `socks5_denied_target_gets_error_reply` (既存・既定policy拒否)、`wstp/tests/gateway_relay.rs` 7試験 (許可ポート/拒否/上限) | **利用可能** (relay部品として。仮想IPv4の付与・内部転送ではない) |
| 仮想GW (SSTP/PPP 側) | `src/router.rs` `Route::GatewayLocal` (dst==server_ip かつ明示許可ポートのみ 127.0.0.1 ローカルサービスへリレー)、GW自宛てICMP Echo応答 | `tests/gateway_invalid_pkt.rs`, `tests/gateway_stress.rs`, `tests/gateway_windows_syn.rs` (実TLS/TCP)、U0 実測 (alice→GW Echo Reply) | **利用可能** (PPP入口のみ。U0調査 §1.1/§1.5 と同一評価) |
| 外部NAT | `src/usernet.rs` (セッション別 netstack-smoltcp TCP/UDP中継 + 非特権ICMP Echo)、`src/router.rs` `Route::External` (完全検証済みIPv4パケット、呼出側は `external_access` 適用義務あり) | `tests/usernet_integration.rs`, `tests/icmp_echo.rs` ほか (実TLS/SSTP/PPP経路) | **利用可能** (PPP入口から) |
| external_access 無効時分離 | `src/config.rs` — NAT/VXLAN 側の `network.external_access` ゲートは実装済み (VXLAN設定は `external_access = true` を要求) | 既存試験あり (NAT/VXLAN側) | SOCKS5経路への適用は**未実装** (経路自体不在) |

## 2. 基線fixture実測 (review指示: 既存ローカル正常fixtureから外部接続なしの1件)

選定: `socks5_connect_echo_and_half_close` (`wstp/tests/socks5_relay.rs`)。
根拠: 127.0.0.1 の in-process TCP echo のみを使用し外部接続なし。SOCKS5 no-auth ハンドシェイク →
CONNECT 成功応答 (`rep[1] == 0`) → 3000B payload 書込み → half-close → echo 完結 (バイト完全一致 assert) →
EOF 到達、という通常データ・正常終了基線を1試験で含む。

実行 (env.sh 適用、toolchain 1.100.1、`cargo test --locked -p wstp-experimental --test socks5_relay socks5_connect_echo_and_half_close`):

| 回 | 実測 |
| --- | --- |
| 1 | 1 passed; 0 failed; 2 filtered out; finished in 30.11s、exit 0 |
| 2 | 同一結果 (30.11s)、exit 0 |
| 3 | 同一結果 (30.11s)、exit 0 |

所要時間は half-close 後の relay task 退避が `RelayLimits::idle_after(30s)` の満了を待つ構成による
(既存fixtureの設計。本ラウンドでは変更しない)。データ中継と正常終了は review 要求どおり
「通常データ・正常終了の基線」として再確認された。既存部品の通常データ契約に、本ラウンドの制約
(メモリ内最小部品に限る補完) のもとで補完可能な不足は特定されなかった — 欠損は部品単位ではなく
**部品間 (SOCKS5入口 ↔ 仮想GW/外部NAT) の接続自体**であり、それは「外部に接続する入口」の追加に
該当するため本ラウンドでは行わない。したがって新規部品・fixtureの追加は行っていない。

## 3. 未実装 (U3 統合本体、本調査では解決しない)

- サーバー側 SOCKS5 入口 (VPNユーザーへの SOCKS5 アクセス提供・仮想IP割当・`Router::route()`/`GatewayLocal`/`usernet` への配線) は `src/` に存在しない。U3 出口条件 (Charlie 発信/応答・複数 CONNECT・GW許可/拒否の仮想ネットワーク経由・external_access 無効時分離) は **NOT RUN のまま**。
- `wstp` crate は `sstp-usernet` と依存関係ゼロ (双方向)。既存 E1 front はクライアント実装側の部品であり、U3 統合の一部としては使えるが統合は未着手。
- 本調査を U3 完了として扱わない (review 指示どおり)。

## 4. 現行HEADの標準musl静的ビルド確認 (review指示 1、RELEASE_PREP_20261228.md §6 手順の再利用)

- 実行日時: 2026-12-28 03:28–03:31 JST。環境: `source /home/makoto/wstp-work/env.sh`
  (TMPDIR=/home/makoto/wstp-work/tmp、CARGO_TARGET_DIR=/home/makoto/wstp-work/builds/target)。
  ディスク事前: /home 空き73G・/ 空き77G・/tmp 使用1% (AGENTS §17 の警告50G/停止30Gしきい値内)。
- 対象: HEAD `94c3536`。版表示・Cargo.lock・feature構成は不変 (依存更新・版番号変更なし)。
- コマンド: `cargo build --locked --release --target x86_64-unknown-linux-musl` (既定featureのみ)。
  完了: **2m23s、exit 0**。
- 成果物: `builds/target/x86_64-unknown-linux-musl/release/sstp-usernet`
  - サイズ: **13,049,232 bytes**
  - SHA-256: **`9f45cd70759606b67ceb4bdf6aa1d22061326f5b4c1ad12986c26de70df4b8cf`**
  - `file`: ELF 64-bit LSB pie executable, x86-64, **static-pie linked, stripped**
  - `readelf -lW` INTERP 行: **0** (PT_INTERP なし)
  - `readelf -dW` NEEDED 行: **0** (DT_NEEDED なし) — 静的PIEは許容 (AGENTS §10.2)
  - 起動確認: `--version` → `sstp-usernet 0.1.0`、exit 0 (ローカル実行のみ。外部接続・実サービス起動・配布なし)
- 保全: `/home/makoto/wstp-work/builds/artifacts/u0-u4-musl-snapshot-20261228/sstp-usernet`
  (コピー後 SHA-256 一致を確認済み)。
- 過去ビルド (RELEASE_PREP_20261228.md §6、HEAD `f710366`): 13,045,136 bytes、
  SHA-256 `064597c6…`。差分は U0〜U4 部分成果 (内部L2モデル・境界部品・route_ipv4入口) の
  ソース変更によるもので、両者とも別途保全済み (既存 host ビルドスナップショット
  `u0-u4-snapshot-20261228/`: SHA `1a88cd89…`)。musl test・OCI smoke は CI要件のまま本ラウンド未実施。

## 5. ビルド・試験資産の整理 (review指示 3、削除なし)

- `builds/target` (host+musl 共有): 28G。本ラウンドのビルドはこの共有targetの増分更新のみで
  重複ビルド領域を作っていない。ビルド後 /home 空き73G (しきい値内)。
- 保全済みスナップショット: `u0-u4-snapshot-20261228/` (host release, `1a88cd89…`)、
  `u0-u4-musl-snapshot-20261228/` (本ラウンド musl, `9f45cd70…`)。削除は一切行っていない。
- R41〜R44 および U1〜U5 の未測定・未達は [V0_2_0_RELEASE_TRACKER.md](V0_2_0_RELEASE_TRACKER.md)
  の該当行のまま維持 (U1禁止宛先・旧応答破棄、U2実コネクター統合、U3統合本体、U4実対向VTEP・VNI境界・実配線、
  U5、R41残、R42 standing NOT PASS、Soak INTERRUPTED 再実施はすべて不変)。

## 6. 秘密情報

本書に秘密情報・認証情報・生ログ全文は含めていない。
