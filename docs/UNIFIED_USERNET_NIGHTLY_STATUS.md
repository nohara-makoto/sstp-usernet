# U-NET 夜間自律開発ステータス（2026-12-17）

- 基準: `feature/unified-usernet` コード `99c9606` + docs 追記（docs コミットは継続更新）。研究 `research/unified-usernet-u3u4` @ `bc93165`。以後、このファイルを継続更新。
- 現在: U1 Gateway/U2 interface/P3 live IPAM integration 完了（commits `d3ae288`/`2aa9764`/`c989b1f`/`6c059fd`/`99c9606`）。U3/U4 は研究ブランチで計画/設計/TUN mechanics smoke 3/3/matrix selftest 5/5（実機PASSなし）。CI run `49900927378`（headSha 99c9606, **success**）: host/gnu 43m42s / musl 43m28s（mandatory 30-min idle 含む）、release/fault/scratch/fmt/clippy も success。旧Soakは INTERRUPTED（再開不要）。master/タグ/Release/本番/新規Soak/U3/U4正式採用は別承認。
- 開始: 2026-12-17（責任者就寝前の夜間自律開発委任）
- 状態: 夜間自律開発を開始。U1 Gateway 実装を第一優先。製品コード/既存仕様の変更は承認範囲内のみ。凍結Soakは不変。master/タグ/Release/本番配備は禁止。
- 関連: `docs/u0/U0_REPORT.md`、`docs/UNIFIED_USERNET_PLAN.md`、`REVIEW`、`DEV_PLAN`、`U0_FEASIBILITY`、`TRACEABILITY`、`ADDENDUMS`、`client-commonization-policy.md`、Issue #9

## 0. 責任者判断（2026-12-17）

- U0 の調査/成立性評価/書面報告を承認。判定: PoC-1 PASS、PoC-2 能動 PASS/受動 BLOCKED、PoC-3 BLOCKED、PoC-4 論理検証 PASS、PoC-5 BLOCKED。未成立部分を PASS 扱いにしない。U0 未解決事項を保持したまま、依存関係のない U1/U2 の開発開始を承認。U3/U4 は研究/隔離PoC/比較評価を承認。プロトコルの正式採用は別途レビュー。
- 開発の正本は Git 文書。開始時にリモート最新と以下を再読: AGENTS.md、AGENDA.md、EXPERIMENTAL_WSTP_SPEC.md、`docs/UNIFIED_USERNET_PLAN.md`、`REVIEW`、`DEV_PLAN`、`U0_FEASIBILITY`、`TRACEABILITY`、`ADDENDUMS`、`docs/u0/U0_REPORT.md`、`client-commonization-policy.md`、Issue #9。
- 夜間自律: 通常の実装判断（関数名/ファイル構成/試験方法/小規模設計）で責任者確認待ちにより停止しない。BLOCKED は 原因調査→制約内代替→可能な部分完了→理由/解除条件記録→独立した次作業へ。無意味な再試行/待機/水増しをしない。実装後は回帰/追加試験/自己レビュー/修正/再検証/文書へ。報告のみで終了しない。全実行可能作業が完了、または残作業が承認/設備不足依存なら最終報告。
- 優先順位: P0 既存24h Soak 保全、P1 U1 Gateway、P2 U2 内部発信/既存外部中継統合、P3 共通IP管理基盤、P4 U3 TUN 双方向研究、P5 U4 VXLAN 統合研究、P6 回帰/品質/CI、P7 文書/レビュー/翌朝引継ぎ。各段階完了後は自動的に次へ。
- U1 承認: `feature/unified-usernet` で製品実装。SSTP/WSTP 双方から共通 Gateway（例 10.100.0.1、固定値の乱打ハードコード禁止、既存設定整合）。確認: Gateway 宛先の共通判定、明示許可サーバーサービス、TCP/UDP 範囲、共通ACL×WSTP ACL、deny 優先、既定無効、拒否時の外部中継フォールバック禁止、DNS 解決後の実宛先、切断時資源回収、既存 SSTP/WSTP 動作維持。既存コード最大再利用、U1 単独試験を作成/実施。
- U2: U1 の必要部分が成立したら開始。SOCKS5/HTTP CONNECT の宛先を共通処理へ統合（Gateway、接続中内部端末、許可 VXLAN LAN、従来外部）。外部は従来ソケット再生成を維持。内部不成立時に外部へ誤フォールバックしない。既存動作/設定互換/認証/認可維持。U3/U4 依存機能はインターフェース設計/単体/隔離ハーネスまで。疑似成功禁止。
- 共通IP: PoC-4 を再評価し、U1/U2/将来の U3/U4 で共有可能な IP 管理基盤を設計。既存仕様内で独立実装可能な部分は実装/単体試験まで（固定/動的、Gateway/broker 予約、重複防止、所有権、世代、切断解放、再利用、旧セッション分離、同時競合、資源上限）。SSTP アドレス割当との互換性を重視。
- U3: 研究用独立ブランチ/worktree。現行 WSTP 受動着信未実装を前提に、U0 候補方式の比較評価（再利用率/実装規模/保守性/TCP-UDP/送信元 IP/MTU-MRU/half-close/回収/メモリ/同時接続/バックプレッシャ/プロトコル互換/Linux-Windows 共通化への影響）。隔離環境の最小 PoC を承認。`unshare -Urn` で可能な範囲を確認し、設備不足でも API 調査/設計/単体ハーネス/模擬通信/試験コードを継続。目標 Alice SSTP1 / Bob SSTP2 / Charlie WSTP TUN の全6方向 TCP/UDP の独立した新規通信（既存接続の応答を新規着信成功に数えない）。新規プロトコル/任意 IP 搬送/破壊的変更の正式採用は未承認。
- U4: U3 に依存しない調査/試験準備。既存 VXLAN 再利用前提、Dave を VXLAN 側試験端末に追加し ABCD 12 方向の試験ハーネスを準備。対向設備が無ければ隔離模擬/単体/試験仕様/再現手順を整備。実対向と模擬を明確に区別。
- クライアント共通化: 既存方針を遵守（Linux/Windows 共通 Rust ソース/CLI/通信コア、OS 依存のみ分離、TUN は Linux クライアント向けオプション/既定 OFF、Windows TUN は将来、サーバーへの TUN 依存/特権混入禁止、musl 静的/Windows native 維持）。将来の共通化に必要な小規模リファクタは承認、大規模全面書き換えは禁止。
- 試験: fmt/check/clippy/test、単体/統合/既存回帰、TCP-UDP データ一致、接続/切断反復、タイムアウト、資源回収、メモリ/FD/スレッド、依存、musl 静的、Windows native CI、ライセンス/SBOM 影響。対象コミット/バイナリ識別/環境/コマンド/終了コードを残し、PASS/FAIL/BLOCKED/NOT RUN を厳密に区別。
- Soak 絶対保全: worktree 07bfb0d、binary af7083ba…、Cargo.lock、Soak プロセス/証跡/自動収集設定を一切変更しない。Soak ホストでは完遂・集計までビルド/負荷試験を行わない。別環境/CI/隔離専用開発環境を優先。不可でもソース読解/設計/コード/試験作成/静的レビュー/文書整備は継続。新候補 24h Soak 開始は今回の承認対象外。
- 実行環境: 利用可能メモリ約 952MiB を考慮（`CARGO_BUILD_JOBS=1` 基本、余裕確認時のみ 2、同時重量ビルド禁止、メモリ/ディスク随時確認、ハングする Podman の無制限再試行禁止、長時間コマンドに timeout、sudo/ホスト設定変更を前提にしない、未承認外部ホスト不使用、自分が始めた試験プロセスのみ回収）。失敗手段に固執せず別手段を検討。
- Git: 製品は `feature/unified-usernet`、研究は `research/unified-usernet-*` または適切な独立ブランチ。小さな論理単位で commit/push（実装/試験/修正/設計判断/検証/再開情報）。定期的にリモート一致確認。他者変更を破棄しない、force push/ブランチ削除禁止。Issue #9 に今回の承認範囲と重要到達点を記録。
- 禁止: master マージ、正式タグ、GitHub Release、本番配備、凍結Soak 介入、サーバー TUN/TAP 依存/追加特権、ホスト routing/FW/sysctl 変更、認証/認可の弱体化、未承認プロトコル正式採用、自作 TCP/IP/暗号、upstream 恒久 fork、無断 unsafe、秘密の Git 登録、試験未実施の PASS、要件の独断削除。

## 1. U0 結果/未解決（継続保持）

- PASS: PoC-1 受動 TCP accept（netstack-smoltcp 0.2.5 + TUN-rs、エコー内容一致）、PoC-2 能動外向き（WSTP client SOCKS5 → server relay → ローカル HTTP）、PoC-4 共通 IP 論理 14/14（論理ハーネス）。
- BLOCKED/NOT RUN: PoC-2 受動（サーバー→クライアント）配送（現行 L4/CLI に経路なし）、PoC-3 TUN ストリーム↔IP パケット ブリッジ/能動方向、PoC-5 VXLAN 双方向（対向/underlay/WSTP TUN 端末/戻り経路）。
- 未解決: 受動配送の許容方式、TUN ブリッジのセマンティクス、共通 IP 実装/所有権/世代の実トラフィック、VXLAN ingress/戻り/送信元、資源/同時着信/キュー初期値。詳細 `docs/u0/U0_REPORT.md`。要件削除なし。

## 2. 開始時ステータス（2026-12-17 02:28 JST 目安）

- Soak: **INTERRUPTED**（責任者によるディスク枯渇対応の計画外停止、2026-12-17 02:57:34 JST、27096/86400s）。24h完走/試験失敗ではない。最終 SUMMARY wstp_ok=172960/sstp_ok=17295/fail=1（最終サイクルの周期 `cargo test` 強制終了由来）、直近健全サイクルは fail=0、RSS 8052 kB/FD 11/threads 9。詳細 `docs/UNIFIED_USERNET_SOAK_INTERRUPTED_20261217.md`。自動収集 `aut_27f2b1849001DabQ9BbXCruvL9` はpaused。旧Soak再開不要。次回の総合耐久試験は統合開発後。
- Git: `feature/unified-usernet` @ `cd3e45b`（/tmp/opencode/unified を再作成、clean）。U1 Gateway のWSTP側実装を着手。
- 環境: `/home` は新300GBディスク `/dev/sdb1` へ移行。03:41 JSTの整理後 `/home` 21G使用/259G空き、`/` 18G/78G空き、`/tmp` 22M/3.9G空き。通常開発は `/home/makoto/build/sstp-usernet/target` + `TMPDIR=/home/makoto/build/tmp`、`CARGO_INCREMENTAL=0`、dev/test `debug=0`。正式/Soak/独立は専用target。旧Soakのビルド制限は解除。Cargo/Rustup 1.100.1。
- 実行方針: まず U1 のコード/試験を準備し、CI（または別環境/隔離）で検証。ビルドは Soak ホストで行わない。メモリ/ディスク/ハングに注意し、失敗手段に固執しない。

## 3. 次の作業（優先順）

1. P1 U1 Gateway: 既存 Gateway/ACL/usernet/router/config の再利用範囲を確認し、SSTP/WSTP 共通 Gateway（例 10.100.0.1、設定可能/既定 OFF、共通ACL×WSTP ACL、deny 優先、拒否時フォールバック禁止、DNS 実宛先、回収、既存動作維持）を実装。U1 単独の単体/統合試験（許可/拒否/TCP-UDP/DNS/回収/既存 SSTP-WSTP 回帰）を作成。CI/別環境で検証し、小さな単位で commit/push。
2. P2 U2: U1 の必要部分成立後、SOCKS5/HTTP CONNECT の宛先を共通処理へ（Gateway/内部端末/許可 VXLAN/従来外部）。外部はソケット再生成、内部不成立時の外部フォールバック禁止、既存動作/認証/認可維持。U3/U4 依存機能は interface/unit/隔離ハーネスまで。U2 試験。
3. P3 共通 IP: PoC-4 再評価、共有 IP 管理基盤の設計（固定/動的、Gateway/broker 予約、重複/所有権/世代/解放/再利用/旧セッション分離/競合/上限、SSTP 互換）。独立実装可能部分を実装/単体試験。SSTP 割当互換。
4. P4 U3 研究: 独立ブランチ/worktree。U0 候補方式の比較（評価軸）、`unshare -Urn` での可能な最小 PoC、設備不足時は API 調査/設計/単体ハーネス/模擬/試験コード。Alice/Bob/Charlie 6 方向 TCP/UDP の独立新規通信目標、既存接続の流用禁止。新プロトコル/IP 搬送/破壊的変更の正式採用なし。
5. P5 U4 研究: U3 非依存。既存 VXLAN 再利用、Dave 追加、ABCD 12 方向ハーネス準備。設備不足時は模擬/単体/仕様/再現手順。実対向と模擬を区別。
6. P6 回帰/品質/CI: 既存回帰、fmt/check/clippy/test、資源/依存/musl/Windows/license/SBOM。CI で検証。修正/再検証。
7. P7 文書/レビュー/引継ぎ: このステータスを継続更新、Issue #9 更新、`docs/UNIFIED_USERNET_NIGHTLY_REPORT_20261217.md`（13 項目）を作成、再開情報を残す。

## 4. BLOCKED/代替/自律の扱い

- BLOCKED 時は 原因調査→制約内代替→可能部分完了→理由/解除条件記録→独立した次作業へ。同一原因の無意味再試行禁止。設備/承認依存の残作業は記録し、実行可能な別作業へ。
- ビルド/試験は CI/別環境/隔離を優先。Soak ホストでは完遂/集計までビルド/負荷しない。別環境不可ならコード/試験/設計/静的レビュー/文書で前進。
- 実行可能な作業が残る限り継続。すべて完了または残作業が承認/設備不足依存なら、夜間報告（13 項目）を保存して最終報告。無意味な待機/水増しをしない。

## 5. 再開情報

- リモート: `git fetch origin && git checkout feature/unified-usernet`（または `research/unified-usernet-*`）。このファイルの「現在」を確認。
- 検証: `cargo fmt --check`、`cargo check/clippy/test`（CI/別環境。Soak ホストでは不可）、P3 live 統合の targeted 回帰（session 13/13、IPAM 9/9、lib 200/0/2、teardown/handshake/router/flow/MRU/keepalive/ratelimit/gateway/usernet/phase/ppp/sstp_ppp_control 40/40/ppp_auth 1/1/tls_generation 8/8）、CI run `49900927378`（headSha 99c9606, **success**: host/gnu 43m42s / musl 43m28s、30-min idle含む、release/fault/scratch/fmt/clippy）、コミット/リモート一致。full local 再実行はNOT RUN（tool timeout）だがCI full test PASS。
- 次アクション: CI は **success** 確認済み（run 49900927378, headSha 99c9606）。P3 live 統合の追加回帰と、必要なら router への generation 導入方針（既存 sid 基準を壊さない）。U3: WSTP TUN クライアント/フロー変換の設計（`docs/U3_WSTP_TUN_INTERFACE_DESIGN_20261217.md`）→単体/隔離ハーネス→ABC 6方向（実対向/模擬区別）。U4: VXLAN 対向/underlay 可用性確認→ABCD 24セル/NOT RUN 記録。U5: CI/品質（musl static、Windows、scratch/rootless/K8s）の実行/記録。依存は `cargo audit` exit 0 / `docs/dependency-tree.txt` / metadata-derived `docs/sbom.cdx.json` を記録、正式ハッシュSBOM/license policy は cargo-deny/cyclonedx tooling pending。Issue #9 更新済み、最終レポート確定。master/タグ/Release/本番/新規Soak/U3/U4正式採用は別承認。
- 記録: 変更/検証/BLOCKED/再開は `docs/UNIFIED_USERNET_NIGHTLY_STATUS.md` と Issue #9 に追記。夜間最終報告は `docs/UNIFIED_USERNET_NIGHTLY_REPORT_20261217.md`。

## 6. 2026-12-17 追記：停止解除/Soak INTERRUPTED/移行/整理/再開

- 責任者が全開発プロセスと24h Soakを手動停止（ディスク容量枯渇対応）。旧Soak継続指示は解除。旧Soakは**INTERRUPTED**（24h完走/試験失敗ではない）。再開不要。次回の総合耐久試験は統合開発後。
- Soak実績: 開始 2026-12-16 19:25:58 JST、最終 02:57:34 JST、`real_elapsed=27096s/86400s`（31.4%）。SUMMARY `wstp_ok=172960 sstp_ok=17295 fail=1`。直近健全サイクル 02:57:32 は `wstp_ok=172959 sstp_ok=17295 fail=0`、RSS 8052 kB/FD 11/threads 9。最終サイクルは周期 `timeout 120 cargo test --test pap_auth pap_external_env` の強制終了/FAILED（UnexpectedEof）由来。`server_exit_rc=0`、ports free、rss_min 7492/rss_max 12416。binary `af7083ba…`（SHA256 `af7083ba4e…42618c`）。console.log SHA256 `e9a92fd4…`（16,403,060 bytes）。証跡は results dir と soak worktree に保全。自動収集 `aut_27f2b1849001DabQ9BbXCruvL9` はpaused（19:35のfalse final collection防止）。詳細は `docs/UNIFIED_USERNET_SOAK_INTERRUPTED_20261217.md` と results/.../INTERRUPTED_20261217.md。
- 移行: `/home` は `/dev/sdb1`（300G ext4）へ。03:41 JST 整理後 `/home` 21G使用/259G空き、`/` 18G/78G空き、`/tmp` 22M/3.9G。git worktree: main 27817e0 [master]、sstp-feature ace9889、integration 9c3c4a1、research 9848e78、soak24 07bfb0d (detached)、sstp-wstp 50c676c、`/tmp/opencode/unified` cd3e45b [feature/unified-usernet]（prunableだったため再作成、clean）。main の未追跡 `deploy/stage/`（binary/BUILD-INFO/sha256）と python3-pip .deb は用途不明/保持。Cargo/Rustup 1.100.1、active toolchain は project の rust-toolchain.toml。
- 整理（承認済み）: `target/debug` 6件（integration 27G + wstp 3.6G、sstp-wstp 8.7G、project/sstp-usernet 7.0G、research 6.7G、feature 1.8G）を削除。/home 76G→21G使用（259G空き）。release 4件、Soak target 1.9G/バイナリ、Cargo cache/Rustup は保持。/tmp の u0/rebuild 系はtmpfsクリアで不存在。/var/tmp container image storage と podman PID 10513 は未確認/保持（用途不明/他プロジェクトの可能性）。記録: `/home/makoto/build/cleanup-20261217.txt`。
- ビルド領域: `/home/makoto/build/{sstp-usernet,tmp}`、`env.sh`/`README`。通常開発は `TMPDIR=build/tmp`、`CARGO_TARGET_DIR=build/sstp-usernet/target`、`CARGO_INCREMENTAL=0`、dev/test `debug=0`（正式/Soak/独立は専用target、正式条件は不変）。AGENTS.md に §17 として追記。SSTP/WSTP成果物は50GB以内目標。
- 自動収集: `aut_27f2b1849001DabQ9BbXCruvL9` をpaused。`evidence.log` にSUMMARYなし、`880496` dead。再開/変更は責任者判断。
- 再開: U1 Gateway（WSTP側のgateway判定/共通ACL/UDP含む）を実装・試験。U2、P3、P4/P5研究、P6回帰へ。CI/別環境で検証。master/タグ/Release/本番/新規24h Soakは別承認。

### 6.1 U1 WSTP Gateway implementation（targeted, 2026-12-17）

- `wstp/src/relay.rs`: `EgressPolicy` に `deny_cidrs`/`allow_public` を追加（deny 優先、allow_public 独立）。`GatewayConfig`（server_ip/ports/enabled）、gateway ACL（明示許可＋127.0.0.1 の明示 deny 優先）、DNS plan（gateway 優先、gateway deny 時は外部へフォールバックしない）、TCP/UDP の 127.0.0.1:<port> ローカル中継、UDP 応答を元の gateway IP/port でフレーム化。
- `src/serve.rs` `build_wstp_config`: 共通 `[egress]` の allow/deny/public と `[wstp] allow_cidrs` の和集合を base policy に、gateway は `cfg.server_ip` + 共有 gateway port リスト。per-user `allow_cidrs` はセッションごとに union（既存）。
- 試験: `wstp/tests/gateway_relay.rs` 6/6（TCP/UDP 許可、拒否ポート、ACL 拒否時のローカル/外部フォールバック禁止）、relay unit 6/6（deny 優先、allow_public OFF、gateway ポート/明示許可、loopback deny、DNS ローカル優先、DNS deny 非フォールバック）、既存 WSTP relay 7/7（socks5 3、udp_engineio 2、udp_relay 2）。
- 検証: full workspace 10 ok/0 fail（policy-builder抽出前）。抽出後は root policy tests 2/2、SSTP gateway 4/4、WSTP gateway 6/6、relay unit 9/9（InternalResolver 3件含む）、既存WSTP 7/7。fmt/check/clippy `--locked --all-targets -- -D warnings` clean。U1 `d3ae288`、U2 interface `2aa9764` でcommit/push。push後CIが全体を再実行。正式ビルド条件は不変、通常開発の build area/flags を使用。

### 6.2 U1 verification/U2 interface（2026-12-17）

- U1: full workspace 10 ok/0 fail（抽出前）。抽出後は root policy tests 2/2、SSTP gateway tests 4/4、WSTP gateway 6/6、relay unit 9/9（InternalResolver 3件を含む）、既存WSTP 7/7。fmt/check/clippy clean。commits `d3ae288`（U1）、`2aa9764`（U2 interface）。push後CIが全体を再実行。
- U2: `InternalResolver` hook（Some/None/Err）をWSTP TCP経路に接続。Noneは従来動作。unit 3/3で Some=内部使用/外部不使用、None=外部へフォールスルー、Err=外部フォールバックなしの拒否を確認。UDP内部/VXLANは未実装（U4依存、ACLでfail closed）。rootへのresolver配線は内部TCP/VXLANスタック整備後の次の工程。疑似成功なし。
- 次: P3 共有IP管理（固定/動的、Gateway/broker予約、所有権/世代/解放/再利用/競合/上限、SSTP互換）を実装/単体試験。U3/U4は研究/隔離PoC/ハーネスへ。

### 6.3 P3 shared IPAM（2026-12-17）

- `src/ipam.rs` + `pub mod ipam`: fixed/dynamic allocation、server/broker/extra予約、per-user single session、generation、release/reuse、pool/max_sessions上限、`deliver_if_current`、snapshot。9 unit tests pass（fixed/dynamic、duplicate、reuse/old-generation rejection、reserved server/broker、pool exhaustion、max_sessions、invalid configs、8-way concurrency + same-user race）。SSTPデータパスは未変更（SessionRegistry/IpAllocator）。ライブregistry/routerへの統合は次の工程。commit `c989b1f`。
- 次: P3 integration/validation（SSTP互換維持）、U3/U4 research branch/harnesses。
- U3/U4 research: branch `research/unified-usernet-u3u4` @ `bc93165`（`docs/U3_U4_RESEARCH_20261217.md`、`docs/U3_WSTP_TUN_INTERFACE_DESIGN_20261217.md`、`docs/U3_WSTP_CLIENT_CORE_API_20261217.md`、`harnesses/u3u4_matrix.py`、`harnesses/u3_tun_smoke.py`。計画/模擬のみでU3/U4実機PASSなし）。TUN mechanics smoke は `unshare -Urn` 内で TUN 作成＋UDP 1往復を 3/3 PASS（harness/feasibilityのみ、WSTP TUN クライアント/ABC 6方向は NOT RUN/BLOCKED）。matrix は `--selftest` 5/5（実フルPASS、模擬/部分/重複FAIL）で全セル/実機モードを要求。client core API 調査: 既存 socks5/http_connect はローカルアプリ向け能動外向き、relay はサーバー側UDPで、server→client の受動受付/フローキー/世代は未実装。CIは `ci.yml` がmaster/PR/dispatchのみのため `gh workflow run CI --ref feature/unified-usernet`（run 49900927378, **success**, headSha 99c9606; host/gnu 43m42s / musl 43m28s、30-min idle含む、release/fault/scratch/fmt/clippy）。ローカル full workspace 再実行はNOT RUN（tool timeout）だがCI full test がPASS。
- 2026-12-17 05:0x JST: P3/U2後の local full workspace 再実行は1800s tool timeoutでSIGTERM、出力0バイト（`tail`バッファ）。テスト失敗ではなくNOT RUN/未完了。残留プロセスなし。CI run 49892153278はcancel/旧commit。targeted testsはpass。full local結果はCI/分割実行で確認し、FAILと誤記しない。
- P3 live integration: `IpAllocator` は共有 `Ipam` を保持し、`SessionRegistry::reserve` は固定/動的を `Ipam` で実行、`Reservation` に generation を保持。`serve` は alloc→reg の順で生成し、ppp_negotiate から allocator 引数を削除。session tests 13/13（固定/動的、世代/旧フロー拒否、固定予約、競合含む）、IPAM 9/9、lib 200/0/2 ignored、session_teardown 10/10、serve_handshake 3/3、router_integration 1/1、tcp/udp flow limit 2/2+5/5、tcp_close 5/5、teardown_cancel 2/2、mru_mtu 6/6、mru_session 1/1、keepalive 9/9、ratelimit 10/10、gateway_relay 9/9、usernet_integration 4/4、phase0/1/2、ppp_neg 5/5、sstp_ppp_control 40/40、ppp_auth 1/1、tls_generation 8/8、fuzz_smoke 7/7。ライブ再接続は `udp_pending_then_disconnect_no_stale_reply`（同一IP再利用後の旧UDP応答拒否）と `repeated_reconnect_does_not_leak_fds_or_ips`（FD/IP回収）で確認。fmt/clippy `-D warnings` clean。commit `99c9606`。CI run 49900927378（**success**, headSha 99c9606）で検証。host/gnu 43m42s / musl 43m28s（mandatory な `idle_30min_tcp_still_works` 既定30分を含む）、release musl static build/verify、fault-injection、fmt/clippy、non-privileged scratch container (real TLS) すべて success。旧 49899066273/49892153278/49899213679 は重複/旧commitのためcancel。ライブSSTPは互換（同じ first-free/dynamic、固定予約、per-user 1）で、IP再利用時に世代が増え `deliver_if_current` で旧フローを拒否。ライブrouterは従来どおり sid 基準。
- Issue #9: 2026-12-17 夜間更新をコメント（https://github.com/nohara-makoto/sstp-usernet/issues/9#issuecomment-7786467346）。CI success/P3/U3-U4/NOT RUN/承認境界を記録。
- U5 quality: `cargo audit` exit 0（316 deps/1651 advisories、no vulnerability markers、環境CA警告のみ）、`docs/dependency-tree.txt`（633 lines/283 packages）、metadata-derived `docs/sbom.cdx.json`（283 components、hashesなし）。`cargo-deny`/`cargo-cyclonedx` 未インストールで正式ハッシュSBOM/license policy は tooling pending。詳細 `docs/DEPENDENCY_AUDIT_20261217.md`。
- U4 VXLAN API: `docs/U4_VXLAN_API_20261217.md`。固定single-VTEP/VNI、inner MTU/flow/generation/ingress/ACL/ICMP方向/purge、unit/integration/real/external 試験。VXLAN核は実装/試験済みで、U4の不足は遠隔Dave/underlay/WSTP TUN端末/ABCD 24セル（NOT RUN/BLOCKED）。

### 6.4 第2次開発 (2026-12-17) — R1/R2-R5

- 指示/承認: 第2次開発指示（R1, R2-R6, U2残, IPAM, U3 PoC, ABC, U4/U5, disk, autonomy, exit）。研究ブランチ試作承認、製品正式採用はPoCレビュー後。master/tag/Release/prod/新規Soak/U3-U4正式採用は別承認。
- 基準/diff: 開始時 製品 `90cc8e2` / code `99c9606` / 研究 `3128b99`。`90cc8e2..HEAD` empty、`99c9606..HEAD` docs only（5337 insertions）。R1 `b22583d`、R2-R5 `d475488`、review doc `docs/UNIFIED_USERNET_REVIEW_PHASE2.md`。
- R1: `build_wstp_base_policy`/server per-user の union→intersection/restriction。base = common explicit allow ∩ WSTP allow（空=明示制限なし、deny union/優先、allow_public AND）、per-user non-empty は base 明示allowと積集合（拡張なし）、空=制限なし。root policy 5/5、wstp relay 12/12（base/per-user含む）、gateway_relay 7/7（新規TCP/UDP積集合統合）、root lib 203/0/2、clippy/check clean。CI 49920927457 (R1) は dispatch後に superseded/cancel、CI 49922758212 (d475488, R1+R2-R5) queued/in_progress。互換: WSTP allow空はcommon維持、per-user非emptyは狭くなる（追加が必要ならbaseへ明示、積集合の都合をドキュメント）。
- R2-R5: `ResolverContext`/`RelayStream`/`BoxedStream`/trait/connect fail-closed、server が username/sid/snap2.generation/deadline/cancel を渡し term でconnect前/中/relayをcancel。wstp relay 12/12（generic duplex Some/context fields/None/Err/cancel-deadline）、gateway 7/7、root 203/0/2、check/clippy clean。R6 UDP内部は U4依存で BLOCKED/NOT RUN、外部UDP/回帰は維持。root実resolver配線/UDP抽象は内部スタック/U4後。
- U3隔離PoC（研究 `a91efd1`）: `u3_isolated_poc.py` 3/3合格（mock/isolated、非主張明記）。受動accept未実装→実ABC NOT RUN/BLOCKED。U4準備（`U4_VXLAN_API` + `u3u4_matrix.py` 24セル, selftest 5/5）完了、ABCD 24セル実測 NOT RUN/BLOCKED。CI deny修正 `59ae790`/`b04810f`/`ff2af4c` で `cargo deny check` 全ok・警告なし、metadata --locked OK。Audit 49929170691 success。IPAM `reserved_extra`回帰追加で ipam 12/12、fmt/clippy clean。CI 49929887757（b04810f）実行中。Windows: matrix/loopbackデータ経路失敗は既存・非導入（TLS確立/ターゲット未到達/UDP timeout、negative合格、artifact 49929234937）。loopbackはff2af4cで強化し 49930759563 再実行中（PASS未宣言）。
- 次: U2残（共通分類/内部-Gateway整合/認証認可/IPAM/非ready/失効/回収/外部・SSTP回帰、U3-U4依存のみBLOCKED）、IPAM追加回帰（同時/重複/固定/枯渇/切断/再利用/旧世代/Gateway-broker/異常終了/上限、SSTP互換; IPAM成立とWSTP IP割当は別項目）、U3隔離PoC実装（research、TUN smoke維持、API/IPライフサイクル/発信-新規着信/TCP-UDP/MTU-MRU/half-close/再接続-cancel/回収/互換、dummy/隔離）、U4試験準備、U5 CI/Windows/OCI/license/SBOM/cargo audit、最終Phase2報告。master/tag/Release/prod/new Soak/U3-U4正式採用は別承認。
- 2026-12-17 最終: Linux CI 49929887757（b04810f, final HEADとコード同一）**success（tests含む全緑）**、49931364220 cancelled(redundant)、Audit 49929170691 success。Windowsデータrelay失敗は既存・非導入（hardened 49930759563で再現、PASS未宣言）。最終報告 `docs/UNIFIED_USERNET_PHASE2_REPORT_20261217.md`（12項目）。
- 2026-12-17 R1回帰（Windows調査・訂正）: Windows失敗は「既存/非導入」ではなく **R1 `restrict_by_user` の base 空×user非空 collapse** とLinux再現で確定（buggy A' TCP FAIL/UDP TIMEOUT → fixed A' PASS/PASS、E' FAIL=弱体化なし、B' PASS、非ループバック私設）。修正 `d79e0d3` + F deny-over-allow TCP/UDP e2e `c464a3f`（2/2）。unit relay 14/14、gateway/socks5/udp/users/root green。**Windows CI 49959754019 success（loopback+matrix、以前失敗）**→ R1回帰が原因と確定。フルCI 49959758021: 非テストjob green、tests(host/musl)実行中（ローカル包括緑・deny test含む）。