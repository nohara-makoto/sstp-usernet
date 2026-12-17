# U-NET 夜間開発レポート（2026-12-17）

- 対象: `feature/unified-usernet`（製品 worktree `/tmp/opencode/unified`）
- 最終コードコミット: `99c9606`（P3 live IPAM integration）。docs 追記: `4e76e4b`, `856019b`, `4889eb4`, `e1dc6a8`, `9bb4633`, `569cd03`, `a7859e1`, `7c4b141`（最新 `7c4b141`）。
- 研究ブランチ: `research/unified-usernet-u3u4` @ `bc93165`（U3/U4 計画/設計/ハーネス、TUN mechanics smoke）。
- 状態: 夜間継続開発中。master 統合/正式タグ/GitHub Release/本番配備/新規24h Soak は未実施（別承認）。
- 本レポートは実測と NOT RUN/BLOCKED を分離して記録する。モック/計画/ハーネスの成功を実機 PASS にしない。

## 1. 旧24h Soak（INTERRUPTED）

- 旧Soakは 2026-12-16 19:25:58 開始、最終 02:57:34、`real_elapsed=27096s/86400s`（31.4%）。**24h完走ではない。試験失敗でもない（計画外停止）。**
- SUMMARY: `wstp_ok=172960 sstp_ok=17295 fail=1`。直近健全サイクルは `fail=0`。最終 fail は周期 `timeout 120 cargo test --test pap_auth pap_external_env` の強制終了/FAILED（UnexpectedEof）由来。`server_exit_rc=0`、ports free、RSS 7492–12416 kB。
- binary SHA256 `af7083ba4ea9f85643683cf49bd2f4a66963a8bad228845156bb72a63c42618c`、console.log SHA256 `e9a92fd4ddfd3f157b21c91670b07b2c9eb2f99c08e7b77de2360cab6100a41d`。
- 証跡: `/home/makoto/sstp-soak-results/integrated-20261216192558/`（console/evidence/serve/http/client.log、INTERRUPTED記録）と `/home/makoto/sstp-soak24` worktree `07bfb0d`。自動収集 `aut_27f2b1849001DabQ9BbXCruvL9` は paused（false final 防止）。旧Soakの再開は不要。総合耐久試験は統合開発後に別途実施。
- 詳細: `docs/UNIFIED_USERNET_SOAK_INTERRUPTED_20261217.md`、results 側 `INTERRUPTED_20261217.md`。

## 2. P3 共有IPAMとライブSSTP統合（完了/検証）

- `src/ipam.rs`（新規）: 固定/動的、server/broker/extra 予約、per-user 1 セッション、世代、解放/再利用、pool/max_sessions 上限、`deliver_if_current`、snapshot。9 unit tests。
- `src/session.rs`: `IpAllocator` は共有 `Ipam` を保持。`SessionRegistry::reserve` は固定/動的を `Ipam` で実行し、`Reservation` に `generation` を保持。`deliver_if_current` を公開。`IpAllocator::allocate_dynamic` は廃止し、固定/動的は `Ipam` 経由。session tests 13/13（固定/動的、世代/旧フロー拒否、固定予約、8-way 競合、同一ユーザー競合含む）。
- `src/serve.rs`: `IpAllocator` → `SessionRegistry` の順で生成し、ppp/connection/handle/supervisor から allocator 引数を削除。ライブSSTPは互換（同じ first-free/dynamic、固定予約、per-user 1）。IP再利用で世代が増え、旧フローは `deliver_if_current` で拒否。ライブrouterは従来どおり session id 基準。
- commit: `c989b1f`（IPAM）、`6c059fd`（起動時IPAM検証/test）、`99c9606`（ライブ統合）。docs 追記（`4e76e4b`〜`7c4b141`、最新 `7c4b141`）。
- 検証: IPAM 9/9、session 13/13、lib 200/0/2 ignored、session_teardown 10/10、serve_handshake 3/3、router_integration 1/1、tcp_flow_limit 2/2、udp_flow_limit 5/5、tcp_close 5/5、teardown_cancel 2/2、mru_mtu 6/6、mru_session 1/1、keepalive 9/9、ratelimit 10/10、gateway_relay 9/9、usernet_integration 4/4、phase0/1/2、ppp_neg 5/5、sstp_ppp_control 40/40、ppp_auth 1/1、tls_generation 8/8、fuzz_smoke 7/7。ライブ再接続: `udp_pending_then_disconnect_no_stale_reply`（同一IP再利用後に新セッションが旧UDP応答を受けない）と `repeated_reconnect_does_not_leak_fds_or_ips`（FD/IP回収）PASS。fmt/check/clippy `--locked --all-targets -- -D warnings` clean。
- ライブrouterのIP再利用は session id 登録解除で旧フローを拒否。`deliver_if_current` は将来の U3/U4 ingress/egress 用に公開（SSTPは従来 sid 基準）。
- CI: `gh workflow run CI --ref feature/unified-usernet`（run `49900927378`, headSha `99c9606`, conclusion **success**）。全ジョブ success: host/gnu 43m42s、musl 43m28s（mandatory `idle_30min_tcp_still_works` 既定1800秒を含む）、fault-injection 1m37s、release musl static 3m15s、fmt/clippy、scratch container 9s。旧 run `49899066273`/`49892153278`/`49899213679` は重複/旧commitのため cancel。ローカル full workspace の再実行は 1800s tool timeout で SIGTERM（出力0バイト）→ **NOT RUN/未完了**（FAILではない）が、CI の full host/musl test が PASS。

## 3. U1/U2（既存実装の維持）

- U1: WSTP 共通 Gateway（TCP/UDP、deny/allow_public、DNS no-fallback、共通ACL、明示ポート）。`gateway_relay` 9/9、relay unit 9/9（InternalResolver 含む）、既存WSTP 7/7、SSTP gateway 4/4。
- U2: `InternalResolver` フック（Some=内部/外部不使用、None=外部、Err=フォールバックなし）を WSTP TCP 経路に接続。unit 3/3。現状 None で従来動作。UDP 内部/VXLAN は U4 依存で未実装（ACL で fail closed）。root への実配線は内部スタック整備後。
- 疑似成功なし。未解決のWAN直接TCPクラウド遮断、`sstpc` の `/dev/ppp` 依存、Windows標準SSTP実クライアント NOT RUN、K8s NOT RUN は保持。

## 4. U3/U4 研究（正式採用は別レビュー）

- 研究ブランチ `research/unified-usernet-u3u4` @ `bc93165`: `docs/U3_U4_RESEARCH_20261217.md`（候補比較、ABC 6方向/ABCD 12方向、隔離/資源/記録、正式採用は別レビュー）、`docs/U3_WSTP_TUN_INTERFACE_DESIGN_20261217.md`（設計/インターフェースのみ）、`harnesses/u3u4_matrix.py`（独立新規接続必須、既存応答を数えない、模擬/計画と実機PASSを分離、phase ごとの全セル/重複/実機モードを要求、`--selftest` 5/5）、`harnesses/u3_tun_smoke.py`（TUN mechanics smoke 3/3）、`docs/U3_WSTP_CLIENT_CORE_API_20261217.md`（既存client coreの能動/受動/フローキー調査、受動受付は未実装）、`docs/U4_VXLAN_API_20261217.md`（既存userspace VXLANのAPI/制約/試験、ABCDはNOT RUN）。
- TUN mechanics smoke: `harnesses/u3_tun_smoke.py` を `unshare -Urn` 内で 3/3 PASS（TUN 作成 10.200.0.1/30、ユーザースペース bridge 経由で 10.200.0.2 へ UDP 1 往復）。TUN read/write と隔離 netns の routing は確認。**WSTP TUN クライアント/フロー変換/ABC 6方向の新規 TCP/UDP は未実装のため U3 の実機 PASS ではない（NOT RUN/BLOCKED）。** `ip`/`python3` は開発時ハーネス専用で、サーバーの実行依存ではない。
- U4: VXLAN は製品では userspace（`src/vxlan.rs`）再利用前提、カーネル module/ホスト routing/FW/sysctl 変更はしない。対向/underlay/WSTP TUN 端末/戻り経路が無いため ABCD 12方向の24セルは NOT RUN/BLOCKED。ハーネス/試験仕様/再現手順の準備を継続。モックの成功だけを実機互換/正式採用にしない。
- `/dev/net/tun` 0666＋`unshare -Urn`（uid 0/フルcaps/TUNアクセス）でU3のTUN層は隔離実行可能。`vxlan` kernel module は未ロードだが製品VXLANはuserspace。

## 5. U5 回帰/品質（実施分）

- 上記の targeted 回帰（lib 200/0/2 ignored、session/teardown/serve/router/flow limit/MRU/keepalive/ratelimit/gateway/usernet/phase0-2/ppp_neg/tls_generation）は PASS。
- 全自動試験の完全な local 再実行は NOT RUN（tool timeout）。CI run 49900927378（headSha 99c9606）は host/gnu 43m42s / musl 43m28s の full `cargo test` を含む全ジョブ **success**（release/fault/scratch/fmt/clippy も success）。
- 静的リンク/musl release のCI検証（release job success）、scratch non-root/all caps dropped/read-only real TLS handshake（CI job success）は確認。Windows標準SSTP実機、Kubernetes は未完了/NOT RUN。依存監査: `cargo audit` exit 0（316 deps/1651 advisories、no vulnerability markers、環境CA警告のみ）で PASS。`docs/dependency-tree.txt`（633 lines/283 packages）と metadata-derived CycloneDX SBOM `docs/sbom.cdx.json`（283 components、no archive/source hashes）を生成。`cargo-deny`/`cargo-cyclonedx`/`cargo sbom` は未インストールで、正式なハッシュ付きSBOM/ライセンスポリシーは tooling pending（NOT RUN）。Windows実機は自動試験と区別して記録する。疑似成功・検証無効化での合格はしない。

## 6. 容量/ビルド領域

- 2026-12-17 時点で `/home` 25G使用/255G空き（9%）、`/` 18G/78G空き（19%）、`/tmp` 28M/3.9G（1%）。警告/停止閾値（/home<50G警告/<30G新規ビルド停止、/<15G/<10G、/tmp≥70%/≥85%）に非該当。
- ビルドは `/tmp/opencode/unified` で `TMPDIR=/home/makoto/build/tmp`、`CARGO_TARGET_DIR=/home/makoto/build/sstp-usernet/target`、`CARGO_INCREMENTAL=0`、dev/test `debug=0`、`CARGO_BUILD_JOBS=2`。正式/Soak/独立は専用target、正式条件は不変。SSTP/WSTP成果物は50GB以内目標。`/home/makoto/build/cleanup-20261217.txt` に整理記録。`/var/tmp` container storage と podman PID 10513 は未確認/保持。

## 7. 未解決/BLOCKED/NOT RUN（重要）

- U3: WSTP TUN クライアント/フロー変換、ABC 6方向の新規 TCP/UDP、受動着信/能動発信の分離、IP再利用/旧世代混入なしの対向試験。TUN mechanics smoke は harness のみ。
- U4: VXLAN 対向/underlay/WSTP TUN 端末/戻り経路、ABCD 12方向の24セル。userspace VXLAN 再利用の設計/ハーネスは準備。
- U2: UDP 内部/VXLAN 実配線（U4 依存）、root への `InternalResolver` 実配線（内部スタック整備後）。TCP フックの unit は PASS。
- 実機/環境: Windows標準SSTPクライアント（MS-CHAPv2/Crypto Binding/IPCP/内部・外部通信/ping/再接続）、Kubernetes、実WAN直接TCP（クラウド遮断）、`sstpc` の `/dev/ppp` 依存、SNIプロキシ実機、証明書ホットリロードのT27-T31は CI/別環境/実機で未完了。scratch non-root/all caps dropped/read-only real TLS handshake は CI job success、Kubernetes は NOT RUN。
- full workspace の local 再実行は NOT RUN（tool timeout）が、CI run 49900927378（headSha 99c9606）で host/musl full test を含む全ジョブ **success**。FAILと誤記しない。
- 旧Soakは INTERRUPTED（24h完走/試験失敗ではない）。再開不要。

## 8. 次のアクション（承認範囲内）

1. CI run 49900927378 は **success**（headSha 99c9606、全ジョブ）で確認済み。次に P3 live 統合の追加回帰と、必要なら router への generation 導入方針（既存 sid 基準を壊さない）。full workspace の local 分割実行は必要なら実施（NOT RUNの補完）。
2. P3 のライブ統合の追加回帰（SSTPハンドシェイク/再接続/IP再利用/固定IP/上限）と、必要なら router への generation 導入方針の設計（既存 sid 基準を壊さない）。
3. U3: WSTP TUN クライアント/フロー変換の設計・単体/隔離ハーネス、ABC 6方向の実対向/模擬の区別。U4: 対向/underlay 可用性確認と ABCD 24セルのハーネス/NOT RUN 記録。
4. U5: CI/品質（musl static、Windows、scratch/rootless/K8s）の実行/記録。依存は `cargo audit` exit 0 / `docs/dependency-tree.txt` / metadata-derived `docs/sbom.cdx.json` を記録済み。正式なハッシュ付きSBOM/license policy は `cargo-deny`/`cargo-cyclonedx` 等の tooling で再実行（pending）。Issue #9 更新済み、夜間最終レポート確定。
5. 各段階終了時に容量監視と Soak/正式条件への影響なしを確認。master 統合/タグ/Release/本番/新規24h Soak/U3/U4正式採用は別承認。

## 9. 再現/証跡

- コード: `/tmp/opencode/unified`（`feature/unified-usernet`、`99c9606` + docs 追記、最新 `7c4b141`）。研究: `/tmp/opencode/research-u3u4`（`@ bc93165`）。
- 主要コマンド: `cargo fmt --all -- --check`、`cargo clippy --locked --all-targets -- -D warnings`、`cargo test --locked --workspace --lib`、`cargo test --locked --test <name>`、`unshare -Urn -- python3 harnesses/u3_tun_smoke.py`、`gh workflow run CI --ref feature/unified-usernet` / `gh run view 49900927378`。
- CI: run `49900927378`（headSha 99c9606, conclusion **success**, 2026-12-16T21:30:19Z 完了、全ジョブ success）。旧 run は cancel。証跡/ログは results dir と CI run に保存。
- Issue #9: 2026-12-17 夜間更新をコメント（https://github.com/nohara-makoto/sstp-usernet/issues/9#issuecomment-7786467346）。CI success/P3/U3-U4/NOT RUN/承認境界を記録。
## 10. 2026-12-17 夜間の実行可能スコープ/引継ぎ

- 完了: P3 live IPAM integration（`99c9606`）、CI `49900927378` success（headSha 99c9606、全ジョブ）、U3/U4 研究/設計/API調査/TUN smoke 3/3/matrix selftest 5/5、U5 `cargo audit` exit 0/dependency tree/metadata-derived SBOM/Issue #9 更新。
- 実行可能/承認待ち: U3 WSTP TUN クライアント/受動受付の実装（API/設計/単体/隔離の次）、U4 遠隔Dave/underlay/WSTP TUN/ABCD 24セル、U5 Windows/K8s/SNI/T27-T31 実機、正式ハッシュSBOM/license policy の tooling。
- ブロック/NOT RUN: U3/U4 実対向/端末/underlay が無いため ABC/ABCD の実機PASSなし。full local 再実行は tool timeout で NOT RUN（CI full PASS）。旧Soakは INTERRUPTED（再開不要）。
- 引継ぎ: master/タグ/Release/本番/新規24h Soak/U3-U4正式採用は別承認。Issue #9 と status/report に記録。秘密は記載しない。

## 11. 第2次開発 (2026-12-17) 開始/R1-R2R5

- 承認: 第2次開発指示（R1, R2-R6, U2残, IPAM, U3 PoC, ABC, U4/U5, disk, autonomy, exit）。研究試作承認、正式採用はPoCレビュー後。master/tag/Release/prod/new Soak/U3-U4正式採用は別承認。
- R1 `b22583d`: base common∩WSTP（空=制限なし、deny優先、allow_public AND）、per-user non-empty は base へ制限（拡張なし）、空=制限なし。root policy 5/5、relay 12/12、gateway_relay 7/7（TCP/UDP積集合統合）、root lib 203/0/2、clippy clean。CI 49922758212 (d475488) queued/in_progress（49920927457はsuperseded/cancel）。
- R2-R5 `d475488`: ResolverContext/RelayStream/BoxedStream/trait/connect fail-closed、server が principal/session/authz generation/deadline/cancel を渡し term でcancel。relay 12/12（generic duplex/context/None/Err/cancel-deadline）、gateway 7/7、root 203/0/2、check/clippy clean。R6 UDP内部は U4依存 BLOCKED/NOT RUN、外部UDP/回帰維持。
- U3隔離PoC（研究 `a91efd1`）: `u3_isolated_poc.py` 3/3グループ合格（mock/isolated、非主張明記）。受動accept API未実装→実ABC 6方向 NOT RUN/BLOCKED（`U3_ISOLATED_POC_20261217.md`）。U4準備（`U4_VXLAN_API` + `u3u4_matrix.py` 24セル, selftest 5/5）完了、ABCD 24セル実測は NOT RUN/BLOCKED。CI deny修正 `59ae790`/`b04810f`/`ff2af4c`（CDLA allow/path version/未使用allow削除）で `cargo deny check` 全ok・警告なし、metadata --locked OK。Audit 49929170691 **success**。IPAM追加回帰 `reserved_extra`（動的除外/固定衝突拒否）追加で ipam 12/12、fmt/clippy clean。CI 49929887757（b04810f, code）実行中。Windows: matrix/loopbackデータ経路の失敗は**既存・非導入**（TLS確立するがtarget未到達/UDP timeout、negative合格、artifact 49929234937）。loopbackステップはff2af4cでプロキシ解除/readiness/retry/診断に強化し 49930759563 で再実行中（PASS未宣言、Windows実行で原因確定）。
- 詳細: `docs/UNIFIED_USERNET_REVIEW_PHASE2.md`。次: U2残/IPAM追加回帰/U3隔離PoC実装/U4準備/U5、最終Phase2報告。旧Soak INTERRUPTED（再開不要）。
- 秘密（パスワード/NTハッシュ/秘密鍵/ペイロード）は本レポート/ログに出さない。
- 2026-12-17 最終: Linux CI 49929887757（b04810f, final HEADとコード同一: diffはdocs/.githubのみ）**success — tests(host/musl)含む全緑**。49931364220（final HEAD dispatch）はredundantでcancel。Audit 49929170691 success。Windowsデータrelay失敗は既存・非導入（hardened 49930759563で再現確定、PASS未宣言）。最終報告 `docs/UNIFIED_USERNET_PHASE2_REPORT_20261217.md`（12項目）作成。
- 2026-12-17 R1回帰（Windows調査・訂正）: Windows失敗は「既存/非導入」ではなく **R1 `restrict_by_user` の base 空×user非空 collapse** とLinux再現で確定（非ループバック私設、buggy A' TCP FAIL/UDP TIMEOUT → fixed A' PASS/PASS、E' FAIL=弱体化なし、B' PASS）。修正 `d79e0d3`（base allow空×user非空→user allowを実効allow、base非空は積集合維持、allow_public/deny base維持）+ F deny-over-allow TCP/UDP e2e `c464a3f`（2/2）。unit relay 14/14、gateway/socks5/udp/users/root green。**Windows CI 49959754019 success（loopback+matrix、以前失敗）**→ R1回帰が原因と確定。フルCI 49959758021: 非テストjob green、tests(host/musl)実行中（ローカル包括緑・deny test含む）。§5の「既存/非導入」「CI全緑」表現を訂正（Linux PASS / Windows は修正前FAIL→修正後success、原因はR1回帰）。