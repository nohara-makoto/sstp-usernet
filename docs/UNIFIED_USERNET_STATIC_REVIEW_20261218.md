# U-NET 既存製品 静的レビュー（2026-12-18）

- 対象: `feature/unified-usernet`（`/tmp/opencode/unified`）、HEAD `6b6c726`。
  製品コードは `99c9606` 系の統合サーバー/WSPTサイドカー。
- 種別: **読み取り専用の静的レビュー**。製品コード・設定・CI・稼働環境の
  変更なし。指摘と修正提案のみを本Git文書に記録する。新しい試験/ビルドは
  実行していない（既存CI/試験結果は文書記載の参照で、再実行ではない）。
- 日付: 2026-12-18。master/タグ/Release/本番/新規24h Soak/U3正式採用は
  別承認のまま。本レビューはそれらを変更しない。
- 対象外: Maildir/メールサービス/システム設定/他プロジェクト/他者プロセスへの
  介入。旧24h Soak は INTERRUPTED のまま保全。未追跡ファイル（
  `deploy/stage/`、`.deb` 等）は保護し、commit に含めない。

## 1. 結論（サマリ）

サンプリングした重点項目に**重大な静的欠陥は見つからなかった**。一方、
以下は「修正提案/記録/追加試験」として残す。

1. テストの誤PASS条件: `tests/session_teardown.rs` の FD/RSS ヘルパーが
   `/proc` 読み取り失敗時に `0` を返すため、リソース漏れ試験が誤って
   PASS し得る（テスト側の修正提案）。
2. 資源上限: クライアント単位の上限と `max_clients` の積で有限だが、ICMP
   未完了の**全体/グローバル上限の明示的な上限・assertは未確認**。
   最大構成（65535 × 1024 ≈ 67M）は有限だが大きい。グローバル上限/試験の
   追加を提案。
3. ライセンス/SBOM: `r-efi` 5.3.0/6.0.0 が
   `MIT OR Apache-2.0 OR LGPL-2.1-or-later` のデュアル。MIT/Apache-2.0 を
   選択すればLGPL義務を回避できるが、SBOM/`deny.toml`/選択記録が未整備。
   `cargo-deny`/`cargo-cyclonedx` は未実行（NOT RUN/tooling pending）。
4. DNS実宛先認可: DNSはIPCPで広告され、通常UDP/TCPとして実宛先へ中継され
   ACL対象だが、DNS解決のインターセプト/分割DNS/統合認可（R-06）は未実装。
   「DNS統合認可」を実装済みとして扱わない。
5. U2はinterface/unit段階: `InternalResolver` hook 3/3（None=従来）、
   rootへの実配線は内部TCP/VXLANスタック後、UDP内部/VXLANはU4依存で未実装
   （fail closed）。WSTP端末IP割当はU3依存。Windows標準SSTP実クライアント/
   K8s/SNI/T27-T31は未完了/NOT RUN。U1 GatewayとP3 IPAMは統合済み。
   U3/U4は研究/隔離PoCで、製品正式採用ではない。

製品コードの変更は行っていない。上記は文書/テスト/CI/ライセンス手続きの
修正提案であり、製品仕様変更ではない。

## 2. 対象と方法

- 読込: `src/acl.rs`, `src/ipam.rs`, `src/session.rs`, `src/router.rs`,
  `src/usernet.rs`, `src/serve.rs`, `src/config.rs`, `Cargo.toml`,
  `Cargo.lock`（TUN/client/raw依存の確認）, `deny.toml`,
  `docs/sbom.cdx.json`, `tests/session_teardown.rs`, 関連integration/unit
  テスト, `docs/UNIFIED_USERNET_TRACEABILITY.md`,
  `docs/UNIFIED_USERNET_NIGHTLY_STATUS.md`,
  `docs/UNIFIED_USERNET_REVIEW_PHASE2.md`。
- 検索: ACL/allow/deny/gateway/DNS/IPAM/generation/stale/resource/limits/
  semaphore/timeout/`cfg(`/`#[ignore]`/`is_active`/unwrap_or/let _/
  TUN/raw/client 依存。
- 限界: 静的読込/検索のみ。動的試験、ビルド、cargo-deny/cyclonedx、
  Windows/musl再ビルド、実クラスタ/K8s/SNI実機は未実行。既存CIの成功は
  文書記載の参照で、本レビューの再試験ではない。行番号は読み取り時点の
  もので、変更によりずれる可能性がある。

## 3. 重点項目レビュー

### R-ACL-1 ACL未設定と明示空集合 — PASS（意味の記録）

- `src/acl.rs:23-50`: `allow_cidrs`/`deny_cidrs` は `Vec` で、config の
  デフォルトは空（`src/config.rs:457-459`）。TOML未設定と明示空配列は
  どちらも空ベクトルに正規化され、現仕様では意味が同じ（明示的制約なし）。
- 判定: `src/acl.rs:52-90`。loopback/link-local/unspecified/broadcast/
  multicast/server_ip/仮想サブネットは常に拒否、IANA special-purpose は
  `allow_cidr` でも拒否、`deny_cidrs` →`allow_cidrs`→`allow_public`の順。
- 試験: `src/acl.rs:215-296`（public default、special/loopback/private/
  CGNAT/deny override/virtual subnet/allow_cidrでもspecial拒否）。
- 提案: 未設定と明示空の等価性をREADME/configに明記。将来「未設定=全拒否」
  を必要とする場合は `Option`/enumで明示し、試験を追加。現状はfail-closed
  （private/CGNATは明示allowなしで拒否、publicはグローバルユニキャストのみ）。
- 製品コード変更: なし。

### R-ACL-2 deny優先 — PASS

- `src/acl.rs:77-84`: `deny_cidrs` が `allow_cidrs`/`allow_public` より先。
  `src/acl.rs:55-76`: 特殊宛先/仮想サブネットはdenyより前/別枠で拒否。
- Gateway用 `is_gateway_denied` (`src/acl.rs:92-102`): 明示denyのみを
  変換前server_ipと変換後127.0.0.1の両方に適用。暗黙の特殊宛先禁止は
  Gateway例外に適用しない（コメントに明記）。
- 試験: `deny_overrides_allow`（`src/acl.rs:239-244`）、special still denied
  even if allow_cidr matches（`src/acl.rs:288-296`）。
- 提案: `allow_public=true` でprivate/CGNATがdeny/未許可のままか、
  Gatewayのdenyが変換前後で効くかの明示試験を追加（現行コード/コメントから
  意図は確認できるが、Gatewayのe2e拒否は別試験が望ましい）。
- 製品コード変更: なし。

### R-ACL-3 allow_publicの意味論 — 観察/記録

- `src/acl.rs:85-88`: `allow_public` は genuine global unicast のみ。
  `src/acl.rs:138-163`: private/RFC1918とCGNAT (100.64/10) は明示
  `allow_cidr` が必要。`NEVER_RELAY_RANGES` (`src/acl.rs:121-136`) は
  allowでも拒否。
- デフォルト `allow_public = true`（`src/config.rs:457`、AGENTS.md 7.1の
  例に一致）。グローバルインターネット宛てを既定で許可する設計であり、
  制限運用では `allow_public=false` + 必要CIDRを明示する。
- 提案: デフォルトの許可性と推奨の制限運用をREADME/config例に明記。
  `allow_public=true` かつ private/CGNAT/specialが拒否される試験を追加
  （既存は `allow_public=false` のprivate/CGNAT試験が中心）。
- 製品コード変更: なし（設定/文書の明確化）。

### R-GW-1 Gateway認可 — PASS/観察

- `src/config.rs:843-855`: gateway port非空かつ `external_access=false` は
  起動エラー（黙って転送しない）、port 0拒否、1..=65535。
- `src/serve.rs:525-550`: WSTP base policyはcommon explicit allowと
  WSTP allowの積、per-user allow_cidrsはbaseの積（空=制限なし、baseを
  広げない）、Gatewayは同じserver_ip/port。SSTP側も `src/router.rs:71-109`
  /`347-353` と `src/usernet.rs:763-870`/`900-1120` でGateway local判定。
- `src/acl.rs:92-102`: 明示denyを変換前後で確認。Gatewayは明示許可ポートの
  積集合に限定され、直接loopback中継はしない（コメント/実装）。
- 提案: ①未許可Gatewayポート/127.0.0.1直接/非Gateway宛てが外部ソケットを
  作らずfallbackしないe2e試験、②送信元IP/セッション所有権の確認、
  ③Gateway例外が暗黙special禁止を意図的に迂回する範囲の文書化。
  現行の静的読みでは明示許可/外部access/denyの積集合に沿っている。
- 製品コード変更: なし（試験/文書）。

### R-DNS-1 DNS実宛先判定 — 指摘（未実装/文書化）

- DNSはIPCPで最大2件広告（`src/serve.rs:2091-2110`, `2929-3126`）。
  クライアントDNSは通常のUDP/TCPとして実宛先へ中継され、ACLの対象
  （`src/acl.rs`, `src/usernet.rs`）。DNS専用のインターセプト/書き換え/
  分割DNS/解決後認可の専用処理は見つからない。
- `docs/UNIFIED_USERNET_TRACEABILITY.md` R-06 は「DNS解決後の実宛先を認可」
  を要求し、統合判定は未実装/計画。NIGHTLY_STATUSもU2のroot resolver実配線/
  UDP内部/VXLAN未実装と記載。
- リスク: OSリゾルバ/分割DNS/キャッシュ/直接DNSの挙動は製品が強制しない。
  「DNS統合認可済み」「DNS漏れなし」と主張できない。重複網/プロファイル分離
  ではクライアント/OS側のDNS設計が別途必要。
- 提案: ①DNSはIPCP広告＋通常relay/ACLであることをREADME/運用文書に明記、
  ②許可DNSサーバーへの到達と、拒否DNS宛てが外部ソケットを作らずfail closed
  なるe2e試験、③U2/root/UDP/分割DNSの未実装ラベルと依存関係の更新、
  ④必要ならDNS-aware policyを将来設計（自動フォールバック禁止）。
- 製品コード変更: なし（U2の仕様/試験/文書の明確化。実装は別承認）。

### R-DNS-1 対応（2026-12-18, commit 079266d）

- 実装範囲の明確化: DNSはIPCPで最大2件広告され、通常のUDP/TCPとして
  ユーザーモードスタック経由で実宛先へ中継され、既存のACL
  （`src/acl.rs`/`src/usernet.rs`）の対象。DNS専用のインターセプト/
  書き換え/分割DNS/解決後認可の専用処理は無い。
- 追加試験（テストのみ）: `tests/dns_acl.rs`。許可されたegress IPの
  UDPスタブには1クエリが到達し応答が返る。拒否されたloopback宛ては
  応答なし、かつホスト側のリスナに0パケット（ソケット未生成/fail closed）。
  結果: PASS（0.99s）。fmt/clippy（-D warnings）clean。
- 残る未実装/非主張: DNS-aware policy、OSリゾルバ/分割DNS/キャッシュ/
  直接DNSの強制、U2のroot/内部リゾルバ実配線、UDP内部/VXLAN（U4依存）は
  未実装/別途。クライアント側のsplit DNS/プロファイル分離はサーバー範囲外。
  TCP DNSは同じrelay/ACL経路だが、本e2eはUDPのみ。よって
  「DNS統合認可済み」「DNS漏れなし」とは主張しない。製品コード/認証認可は
  変更なし。レビューの①③（範囲明記）と②（UDP許可/拒否e2e）を対応、
  ④（DNS-aware policy）は将来設計項目として残す。

### R-IPAM-1 IPAM所有権/世代 — PASS（単体/統合の範囲）

- `src/ipam.rs:110-310`: fixed/dynamic/reserved/server/brokerの所有権、
  固定の動的除外、重複/範囲/予約衝突の検証、割当/解放/世代増加、
  `deliver_if_current` で旧世代フローを拒否。`max_sessions` は
  `max_clients`（`src/session.rs:104-160`）。
- 試験: `src/ipam.rs:346-510`（fixed/dynamic除外、再利用で新世代、古い
  フロー拒否、server/broker予約、reserved_extra、固定重複/範囲外）、
  `src/session.rs:342-540`、`tests/session_teardown.rs` の再接続FD/IP漏れ
  試験。切断/再利用/旧フロー拒否の単体・統合の根拠がある。
- 提案: 実際のSSTP/PPPセッション切断→再接続→同一IP再割当で、inflightの
  TCP/UDPパケット/フローが新セッションに配送されないe2e試験（パケット注入/
  フローキー/世代）を追加/確認。単体の世代拒否は強いが、e2eの証明を
  明確にする。IPAMはIP単位の世代で、セッションID/フローキーと併用。
- 製品コード変更: なし（試験追加の提案）。

### R-STALE-1 切断後の旧フロー — PASS/部分

- `src/session.rs:157-270`: RAII reservation/dropでIP/session ID解放、
  世代チェック、`deliver_if_current`。`src/router.rs` は未割当/予約/旧
  セッションを外部へ漏らさない/削除する方向。`src/usernet.rs` は
  フロー/ソケットのidle/タイムアウト/セッション終了処理。
- `tests/session_teardown.rs`: NAT停止後の新外部ソケットなし、再接続FD/IP
  漏れ、切断/再接続の回帰。`tests/teardown_cancel.rs`,
  `tests/session_teardown.rs` が既存。
- 提案: inflightフロー/送信中パケットを含む旧セッション→新セッションの
  e2e（TCP half-close/UDPフロー/同一IP再利用）を追加し、unitとe2eを
  分けて記録。現行はRAII/世代/回帰で強いが、旧パケット注入のe2eは
  追加が望ましい。
- 製品コード変更: なし（試験提案）。

### R-RES-1 資源上限/回収 — 指摘（グローバル上限の明示）

- `src/config.rs:468-540`: 既定/範囲（max_tcp/max_udp 1..=65535、
  max_icmp_pending 1..=1024、timeout 1..=86400/60、rate 1..=1000）。
  `src/config.rs:721-722`: max_clients 1..=65535。`src/usernet.rs:514-560`:
  クライアントごとのTCP/UDP/ICMP semaphore/limits、`702-870`/`900-1120`/
  `1333` の接続/UDP/ICMP中継、idle/期限。`src/session.rs` RAII。
- 評価: クライアント単位と max_clients の積で全体は有限。ただしICMP未完了
  の**明示的なグローバル上限/集約assert**は未確認。最大 65535×1024 は
  有限だが大きく、メモリ/FD/タスクの集約リスク。TCP/UDPも
  max_clients×per-clientの積。`max_clients` を運用で制限するか、
  グローバル上限/警告/assertを追加するのが望ましい。
- 提案: ①グローバル上限（例: ICMP pending、TCP/UDPフロー）の設定/導出/
  assertを設計し、必要ならproduct maxを下げる、②集約上限の試験、
  ③既存のper-client semaphore/回収/teardown試験を維持。RSS/FDは
  `session_teardown` の120サイクルで確認（ただし下記R-TEST-1の
  ヘルパー問題に注意）。
- 製品コード変更: なし（仕様/試験/設定の提案。必要なら別承認で実装）。

### R-RES-2 テストの誤PASS（FD/RSSヘルパー） — 指摘（テスト修正提案）

- `tests/session_teardown.rs:519-540`: `open_fd_count`/`read_rss_kb` が
  `/proc` 読み取り/解析失敗時に `0` を返す。`repeated_reconnect_...`
  は `after_fd <= baseline_fd + 4`、`after_rss <= baseline_rss + 4096` を
  判定するため、読取失敗で baseline=after=0 になり、漏れがあっても
  PASSし得る（Linux以外/コンテナの/proc不可でも同様）。これはテストの
  誤PASS条件。
- 提案: ヘルパーを `Result<usize/u64, Error>` にし、失敗時はテストを
  fail（または `cfg(target_os = "linux")` で明確なskip/エラー）。baseline/
  afterの読取成功をassert。可能ならFDだけでなくソケット/タスク/内部
  リソースの観測も分ける。テスト-only修正で製品コードは変更しない。
- その他の `let _` はcleanup/意図的無視、`unwrap_or(9999)` は
  `phase7_measure` のignored manual測定、`unwrap_or(0)` は上記の
  FD/RSS。`is_active` は製品src/testsに未検出（研究ハーネスはP0で
  ESTABLISHED化済み）。`#[ignore]` は long UDP TTL、manual Phase 7測定、
  bench のみで、認証/セキュリティのignoredは検出されず。無視試験の
  件数/理由をCI/レポートで可視化する。

### R-RES-1/RES-2 対応（2026-12-18, commit 30729d2）

- R-RES-2 対応済み（テストのみ、製品コード変更なし）:
  - `open_fd_count_from`/`read_rss_kb_from` を純粋なパーサーにし、`open_fd_count`/
    `read_rss_kb` は `Result` を返す。`/proc` の読取失敗、`VmRSS` 欠落/不正は
    `0` ではなく `Err`/`None` になる（誤PASS防止）。
  - ヘルパ単体試験: 欠落パス→Err、`VmRSS` 欠落/非数値→None/Err、正値→Some/OK。
  - 120サイクル試験は baseline/after の読取成功と正値（>0）を assert し、
    非Linuxでは `cfg(target_os="linux")` で明示スキップ（PASS扱いしない）。
  - 実測: baseline_fd=12 → after_fd=11、RSS 20552→20664 KB、120サイクルで
    リークなし、PASS。
- R-RES-1 部分対応（テストのみ、製品コード変更なし）:
  - `tests/global_resource_limits.rs` を追加。TCP/UDP とも
    `max_clients=2 × per-client=2` の集約容量4を実測:
    - 全NクライアントをMフローで満たした後、5本目のフローはOS接続/受信を
      増やさない（accepts/active/サーバDatagram数が不変）。
    - 確定RSTでスロットを解放した後、同じ集約内で再接続でき、active/accepts
      が期待どおりに戻る（permit reuse）。
    - サーバーは生存し、shutdownまで正常。
  - 結果: TCP/UDP 2試験 PASS（2.41s）、fmt/clippy（-D warnings）clean。
  - 残る制限: ICMP pending は依然クライアント単位で、独立したグローバル
    cap/集約assert/警告は製品に無い。集約の最悪値は有限
    （max_clients × max_icmp_pending_per_client、設定上限 1..=65535 と
    1..=1024）だが大きくなり得る。ハードなグローバルcap/warn/assertや
    運用maxの引き下げは製品変更/別承認とする。TCP/UDPの集約は本試験で
    明示的に確認済み。
  - ICMPグローバル上限は設計/分析のみ（未実装）:
    `docs/UNIFIED_USERNET_ICMP_GLOBAL_LIMIT_DESIGN_20261218.md` に必要性、
    現行/実効の集約上限（チャネル32の効果を含む）、FD/タスク/メモリの
    定性的コスト、互換性、試験方法、`#[ignore]` 7件の実施条件/理由を記載。
    実装は製品変更/別承認。
- 未解決（R-TEST-1）: `#[ignore]` の件数/理由のCI可視化と、セキュリティ/
  資源/回収のassertに default/0/タイムアウト成功を使わないチェックリストは
  未実施（CI/テスト整備）。

### R-PLAT-1 Windows/Linux共通コード — 観察/PASS

- `src/` に `cfg(target_os)`/unix/windows分岐は検出されず、std/tokioの
  共通コード。WSTPクレートは `cfg(unix)`/`cfg(windows)` でファイル権限/
  icacls等の小さいシーム（`wstp/src/cli.rs`）のみ（方針に一致）。
  featureは `wstp`（default）、`fault-injection`（test）、
  `insecure-debug-pap`（debug/テスト）で、`cfg(feature)` のみ。
- 提案: CIでhost/gnu/musl（必要ならWindows）のbuild/check/clippyを維持し、
  サーバーのWindows固有動作は未検証として区別。client/server/TUN依存の
  分離を続ける。Windows標準SSTP実機/K8s/SNIはNOT RUN/別承認。
- 製品コード変更: なし。

### R-FEAT-1 feature依存関係 — 観察/PASS（debug featureの注意）

- `Cargo.toml:17-27`: default `wstp`（maintenance sidecar）、optional
  `wstp-experimental`/`engineioxide`、test-only `fault-injection`、
  `insecure-debug-pap`（debug_assertions要求、release禁止）。root依存に
  TUN/client/rawはなし（`Cargo.lock`/grepでもtun2socks//dev/net/tun/
  raw/packetなし）。serverはunprivileged/TUN-free。
- 提案: ①release/CIが `insecure-debug-pap` を有効化しないことを
  ビルド/feature検査で保証、②`--no-default-features` のSSTP-onlyビルド
  とdefault wstpビルドの回帰、③TUN/client/raw依存のCIガード
  （cargo-tree/dependency/binary string）、④debug PAPのruntime
  debug_assertions/文書化。`insecure-debug-pap` は既定で無効のまま。
- 製品コード変更: なし（CI/文書の提案）。

### R-TUN-1 サーバーへのTUN依存混入 — PASS

- `Cargo.toml`/`Cargo.lock`/`src` に tun/tun2socks//dev/net/tun/raw packet/
  AF_PACKET の依存/使用なし（コメント/PoC/docのみ）。serverはuser-mode/
  unprivileged。`poc_phase1.rs`/`lib.rs` のPoC注記はTUNなし。
- 提案: CIの依存ツリー/バイナリ文字列/ビルドガードで将来混入を検出。
  ポリシー（serverにTUN/特権なし）を機械的に維持。製品コード変更なし。

### R-LIC-1 ライセンス/SBOM — 指摘（デュアルライセンス/選択/ツール）

- `docs/sbom.cdx.json`: 283 components。`r-efi` 5.3.0/6.0.0 が
  `MIT OR Apache-2.0 OR LGPL-2.1-or-later`。MIT/Apache-2.0を選択すれば
  LGPL義務は回避可能だが、SBOM/リリースノート/`deny.toml` に選択/
  NOTICEが未記録。`deny.toml` のallowにLGPLは無く、cargo-deny未実行。
  WSTPの `LICENSES.md` は「GPL/AGPLなし」だが、LGPLはデュアルで
  選択可能という区別が必要。
- 提案: ①r-efiのMIT/Apache-2.0選択をSBOM/NOTICE/リリースノートに記録、
  ②`cargo-deny`（license/bans/sources）と`cargo-cyclonedx`（hash付き）を
  実行し、結果/限界を更新、③r-efiが最終バイナリ/依存で実際に使われるか
  確認（未使用ならSBOM/依存の整理も検討）、④必要ならdenyポリシー/
  デュアル選択の表現を整備。製品コード変更なし。
- 注意: 正式な法務/配布条件判断は owner/法務の別承認。NOT RUNを
  PASSにしない。

### R-LIC-1 対応（2026-12-18, commit 079266d）

- `cargo deny check`（cargo-deny 0.22.3）: advisories ok, bans ok,
  licenses ok, sources ok。`deny.toml` はLGPLをallowしておらず、
  r-efiの `MIT OR Apache-2.0 OR LGPL-2.1-or-later` はMIT/Apache-2.0の
  選択で通過する（LGPL-2.1-or-laterは発生しない）。
- r-efi 5.3.0: getrandom 0.3.4経由のtarget-specific（UEFI）で、Linux
  ホストのbuild graphには無い（`cargo tree -i` host: nothing）。r-efi
  6.0.0: aws-lc-sysのbuild-dependency（build-only）。いずれもlinux
  x86_64バイナリにリンクされない。
- SBOM: cargo-cyclonedx 0.5.10（`--format json --target all`）で
  `docs/sbom.cdx.json` を再生成。282 components、281にhash（root
  packageは本質的にhashなし）、r-efi 5.3.0/6.0.0とwstp-experimentalを含む。
  これはresolve-graph SBOM（target-specific/build依存を含む）で、
  link-graph専用ではない。linuxバイナリにr-efiは含まれない。
  再生成はSOURCE_DATE_EPOCHで再現可能（ツール/コマンドを記録）。
- 限界/NOT RUN: 法務/配布条件の正式判断はowner/法務の別承認（NOT PASSに
  しない）。link-graph専用SBOMは未生成。NOTICEファイルは未追加
  （SBOMのexpressionと本記録で選択を残す。リリース手順がNOTICEを
  要求する場合は追加）。旧283 components/0 hashのSBOMを置換。
  製品コード変更なし。

### R-TEST-1 テストの誤PASS条件 — 指摘/記録

- 上記R-RES-2のFD/RSSヘルパーが主要。加えて: `#[ignore]`は
  `vxlan_integration.rs:302`（long UDP TTL）、`phase7_measure.rs:213/260/
  313/384`（manual測定）、`vxlan.rs:1608/1668`（bench）で、認証/ACL/
  Crypto Binding/資源回収のignoredは検出されず。`let _`はcleanup/
  意図的無視が中心。`unwrap_or(0)`はR-RES-2、`unwrap_or(9999)`は
  ignored manual測定。`is_active`は製品に未検出。
- 提案: ①R-RES-2のヘルパーをfail-closedに、②default CIでignored件数/
  理由をレポート、③セキュリティ/資源/回収のassertにdefault/0/タイムアウト
  成功を使わないチェックリスト、④unitとe2e/実機を分けたPASS表記。
  製品コード変更なし（テスト/CI）。

### R-TEST-1 ignored inventory（2026-12-18, grep count=7）

- `tests/phase7_measure.rs:213,260,313,384` — manual Phase 7a-3c measurement (4).
- `tests/vxlan_integration.rs:302` — long: waits past the 60s UDP flow TTL (1).
- `src/vxlan.rs:1608,1668` — perf bench, run explicitly with `--ignored` (2).
No authentication/ACL/Crypto Binding/resource-reclamation test is ignored.
CI/tooling for an ignored-count report and a check that security/resource
tests are not ignored is NOT RUN (not claimed as PASS). `#[ignore]` here is
manual/bench/long-running only; the default suite remains green for these
categories. The R-RES-2 helper fail-closed fix and the new aggregate/DNS e2e
tests are not ignored.

### R-U2-1 U2未完成/依存 — 指摘（ステータス/統合）

- U2はinterface/unit段階: `InternalResolver` hook（Some/None/Err）3/3、
  None=従来。rootへの実配線は内部TCP/VXLANスタック整備後。UDP内部/
  VXLANはU4依存で未実装（ACLでfail closed）。WSTP端末IP割当はU3依存
  （IPAM成立とは別）。Windows標準SSTP実クライアント/K8s/SNI/T27-T31は
  未完了/NOT RUN。U1 GatewayとP3 IPAMは統合済み。U3/U4は研究/隔離PoCで
  製品正式採用ではない（NIGHTLY_STATUS/REVIEW_PHASE2）。
- 提案: ①U2の「unit/interface合格」と「end-to-end未配線/UDP未実装」を
  文書/CIで明確に分離し、疑似成功を避ける、②root/UDP/分割DNSの
  実施順序とU3/U4依存マトリクスを更新、③Windows実機/K8s/SNI/T27-T31を
  NOT RUN/別承認として記録、④U2の完了条件に実配線/拒否/非フォールバック/
  資源/回収を含める。製品コード変更なし（文書/計画/試験）。
- U3/U4依存: U2 UDP内部/VXLANはU4、WSTP端末IPはU3。U2のTCP内部/rootも
  内部スタックに依存。U2の外部relay/Gateway/ACL/IPAMは既存で維持。
  U3/U4の不成立でU2の外部/既存動作を落とさない（非フォールバック/失敗を
  明確に）。正式採用/マージ/Release/Soakは別承認。

## 4. 修正提案の優先/担当（提案のみ）

| 優先 | 項目 | 種別 | 提案 | 製品コード変更 |
|---|---|---|---|---|
| 高 | R-RES-2 FD/RSSヘルパー | テスト誤PASS | 対応済み 30729d2: Result化/fail-closed、Linux明示、ヘルパunit test | なし（テスト） |
| 高 | R-U2-1/U2-U3U4 | ステータス/統合 | unit/e2e分離、依存/順序、NOT RUN明記 | なし（文書/計画） |
| 中 | R-LIC-1 | ライセンス/SBOM | 対応済み 079266d: cargo-deny OK、hash付きSBOM（282/281）、r-efiはtarget/build-only・非リンク | なし（手続き/SBOM） |
| 中 | R-RES-1 | 資源上限 | TCP/UDP集約試験（30729d2）＋ICMP設計/分析（20261218、未実装/別承認） | 仕様変更は別承認 |
| 中 | R-DNS-1 | 未実装/文書 | 対応済み 079266d: 範囲明記＋UDP許可/拒否e2e。DNS-aware policyは将来 | 実装は別承認 |
| 低 | R-ACL-1/3, R-GW-1, R-IPAM-1, R-STALE-1 | 記録/追加試験 | 等価性/デフォルト/Gateway e2e/e2e stale | なし（試験/文書） |
| 低 | R-PLAT-1, R-FEAT-1, R-TUN-1 | CI/ガード | feature/TUN依存/release guard/--no-default | なし（CI） |
| 低 | R-TEST-1 | テスト規律 | ignored可視化/チェックリスト/default成功禁止 | なし（CI/テスト） |

## 5. U2/U3/U4の再評価（依存関係）

- U1 Gateway: 統合済み（WSTP/SSTPのgateway判定/common ACL/積、test/comment）。
- U2: interface/unit（InternalResolver 3/3、None従来）。root実配線は内部
  TCP/VXLAN後、UDP内部/VXLANはU4依存で未実装（fail closed）。WSTP端末IPは
  U3依存。外部relay/Gateway/ACL/IPAMは既存。U2のend-to-end完了ではない。
- P3 IPAM: 統合済み（固定/動的/予約/世代/解放/再利用/旧フロー拒否の
  単体と再接続FD/IP回帰）。
- U3 TUN双方向/ABC: 研究/隔離PoC（実機PASSなし）、U4 VXLAN双方向:
  研究/計画。U2のUDP内部/VXLANとWSTP端末IPの前提。製品正式採用ではない。
- 結論: U2を「完了」と表現しない。U3/U4不成立時もU2の外部/既存動作を
  維持し、内部不成立はfail closed/非フォールバック。正式採用/マージ/
  Release/Soak/本番は別承認。

## 6. 未検証/限界

動的試験/ビルド/ cargo-deny/cyclonedx/Windows/musl再ビルド/実クラスタ/
K8s/SNI/Windows標準SSTP実機/実顧客は未実行。本レビューは静的読込/検索の
結論で、PASSは「現行コード/文書/既存試験記録の静的確認」であり、動的
保証ではない。行番号/コミットは時点依存。正式なセキュリティ/法務/リリース
判断は別レビュー/承認。