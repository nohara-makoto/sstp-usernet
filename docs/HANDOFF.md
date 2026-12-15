---
# 【feature/pap-saslauthd-vxlan 進行中】Phase 8/9/10実装、外部CI feature-check全PASS

> 追記（2026-12-14）: 外部CI feature-check run `49158609615`（HEAD `9da71be`）は
> fmt・clippy3構成・lib単体・PAP/saslauthdモック統合・VXLAN統合（モックVTEP）・musl check に加え、
> **実LinuxカーネルVXLAN VTEP相互運用（peer netns上のvxlanデバイス＋ブリッジ、UDP/TCP実通信）もPASS**。
> 実saslauthd相互運用は `sasl2-bin`（Ubuntu 26.04収録、PAMバックエンド）で**PASS**
> （正/誤パスワード・未知ユーザー・peer UID不一致・停止時fail-closed・再起動復旧をCIで確認）。
> 第3回レビューQ2〜Q4対応済み（フロー上限の全経路共通化・ingress宛先ポート修正・TCP状態機械の対称化・
> ICMP型別キーと期限/sid照合・ARPの実センダ検証・SO_REUSEADDR除去）。
> 第4回レビュー対応後（HEAD `c88ff42`）のメインCI run `49285189851` も全7ジョブPASS。
> 最終整理（2026-12-15）: B2/B3修正 `4d0f50c`（VXLANフロー世代ガードによるロールバック安全化・
> ICMP Echo起点方向の全経路分離・TTL満了時のフロー未登録/未更新・ARP送信元検証、
> saslauthd輸送エラー時のNak＋交換終了でOTP二重消費を防止）＋`8a13587`。
> B1 `fad4382`: CIのsaslauthd停止/再起動ステップからcontinue-on-errorを除去（厳格化）、
> OCIにPAP（I）/saslauthd（J）/VXLAN（K）スクリプトをrun-allへ統合。
> feature-check run `49333585542`（HEAD `8a13587`）・`49337858559`（HEAD `fad4382`）とも全ジョブPASS。
> 最終試験（2026-12-15、HEAD `04ccb4b`コード）: musl release SHA-256 `1f5c93e5…`（PT_INTERP/DT_NEEDEDなし）、
> OCI run-all通し rc=0・全96検査PASS（証跡 `/tmp/opencode/sstp-oci-results/20261215073230`）、
> メインCI dispatch run `49406996177`（HEAD `04ccb4b`コード）全7ジョブPASS（host/musl全回帰含む）。
> 【開発凍結・最終確認 2026-12-15】基準HEAD `8595eb1` に対する最終メインCI dispatch run
> `49443102415` も全7ジョブPASS。musl release SHA-256 `1f5c93e5…abf`（8595eb1でも同一・製品コード不変）。
> 生ログ保全先: `/home/makoto/sstp-evidence-archive/20261215-final-8595eb1/`（MANIFEST.txt参照）。
> 単一製品プロセスSoak（`tests/product-soak.sh`、PAP/Argon2id・同一serveプロセスへの外部クライアント反復・
> RSS/FD/threadsを毎サイクル記録）は120s検証で157サイクルPASS（RSS 8504kB安定・FD10）。
> 3600s本試験はPASS: 実稼働3603s（11:06:16–12:06:19）、成功4630・失敗0、RSS 8248→8588kB、FD=10一定、
> threads 8–9、serve.log ERROR=0（WARNはセッション終了時のNATタスク終了通知が主）、正常終了rc=0・ポート解放。
> 生ログは `/home/makoto/sstp-evidence-archive/20261215-final-8595eb1/product-soak-3600s/` に保全。
> なお本試験はPAP/Argon2idであり、実saslauthd/VXLANの単一プロセス長時間試験とは区別する。
> なお3600s反復耐久試験（`feature-soak.sh`）はcargo-test反復であり単一プロセス連続稼働とは区別する。
> feature-check run `49413386225`（HEAD `83bf59d`、T36/T42/Soak追加後）も全ジョブPASS
> （新設 `feature-short-soak` 含む）。T36遅延成功/再送再利用、T42期限切れ単体、
> T37実バイナリ拒否、新機能Soakスクリプトを追加。
> （実saslauthd厳格ステップ・実カーネルVXLAN・240s短Soak込み）。統合OCI run-allの通し実行は本セッションではNOT RUN。
> 実カーネルVXLAN試験はUDP/TCPに加えICMP Echo・ARP解決（静的neigh無し）までPASS。
> レビューP1〜P5対応済み（VXLAN受信検証・ACL徹底・セッション厳密配送・TCP状態機械・型別ICMPキー・
> ライフサイクル・PAP再送のMAC照合と各フェーズ処理・秘密RAII化）。
> ローカルビルドはSoak完了まで引き続き行わない（完了後に同一コマンド群でローカル再確認する）。
> **Soak run2 最終結果（2026-12-14）**: 24時間完遂（実稼働86,409秒、サイクル2,877回すべてTLS成功・失敗0・infra_fail=0、セッション生成11,508回、RSS 6,236→7,496 kBで安定、FD全期間10、スレッド{2}、WARN/ERROR 0、サンプル欠損なし）。正常終了とポート解放を確認。証跡は `/home/makoto/soak-archive/run2-final/`、対象commit `a4d4548` / SHA `f3f12f94…`。前回12時間01分の中止証跡（`20261213023905`）とは区別して保持する。
> メインCI dispatch run `49160290613`（HEAD `7bf4767`、コードは `9da71be` と同一）も全7ジョブPASS。
> 第3回レビュー対応後（HEAD `605db94` のコード）にもメインCI run `49194750950` で全7ジョブPASSを確認済み。
> 既知の仕様相違: 現行Crypto Binding実装はSHA-256のみ対応でありSHA-1互換処理は存在しない
> （AGENTS.md §15.1.1の「既存のSHA-1互換処理」との相違として記録する。SHA-256の既存動作を維持し、
> SHA-1追加の要否は別途判断する）。

> **この節が最新状態。以下は履歴として保持。**
> 基準: master `27817e0`（feature文書 `df921e5` から分岐）。作業は専用worktree `/home/makoto/sstp-feature`。
> 旧masterの24h Soak run2（対象 `a4d4548` / SHA `f3f12f94…`、証跡 `/home/makoto/sstp-soak-results/run2/`）は同一ホストで実行中であり、
> ローカルでのビルド/負荷試験はSoak完遂まで行わない（AGENTS.md §15.5）。コンパイルと対象試験は
> GitHub-hosted Actions（feature-check）で実施し、メインCIもdispatch済み（結果は本節末尾に追記する）。

## 実装済み（commit順）

- `8ecc830` Phase 8a/8b基盤: `[auth].mode`（既定mschapv2・後方互換）、`max_parallel_hashes`（1..=4既定2）、`[auth.saslauthd]`設定と検証、users.tomlのモード別資格情報検証、Argon2id PHC検証/生成/照合ヘルパー、PAPパスワード検証、ダミーPHC。依存追加は `argon2`（password-hash feature）のみ。**Cargo.lockは未更新**（初回ビルド時に解決・固定する）。
- `1f10534` Phase 9a中核: `src/saslauthd.rs` ワイヤ形式コーデックとTokio UnixStreamクライアント（1接続1要求、全体タイムアウト、同時要求は非ブロッキング拒否、peer UID確認を送信前に実施）。
- `95f58b7` Phase 8a/8c中核: PPP PAPコーデック（RFC1334）、LCP認証方式の設定連動（PAP=`0xC023`）、PAP認証ループ（再送再利用=HMAC照合、ゼロHLAKでのCrypto Binding、既存network_ready条件不変）、Argon2idバックエンド（spawn_blocking＋permitを計算終了まで保持、未知ユーザーも同コストのダミー照合）、平文デバッグバックエンド（feature＋debug_assertionsの二重ゲート）、saslauthdバックエンド（local_allowlist/backend_authorized）。
- `a728c1f` CLI: `hash-password`/`init` へ `--auth-mode mschapv2|pap_argon2id`（既定mschapv2で後方互換）。
- `871d135` テスト追加: `tests/pap_auth.rs`（T32/T33相当の統合）、`tests/saslauthd_mock.rs`（T38相当のモック、peer UID不一致・欠落ソケット含む）。
- `28cc52a` Phase 10a: `src/vxlan.rs` RFC7348コーデック＋最小ARP、`[network.vxlan]`設定と検証（VNI範囲・非特権ポート・重複排除・VPNサブネット/リンクとの非重複・デフォルトルート拒否）。
- `9806327` 設定/ユーザー検証の単体テスト追加（T34の一部）。

## 初回コンパイル確認結果（外部CI、2026-12-13）

GitHub-hosted Actions の feature-check（run `49126811410`、HEAD `c84b891`）で
fmt・clippy3構成・lib単体・PAP/saslauthd統合・musl check が全PASS。
誤っていたAPI仮定は以下に修正済み（再掲は不要）:

1. `PasswordHash::new`（`FromStr`ではない）、`Version` は `password_hash` に無い
   → PHC文字列セグメントで版/方式を確認。ソルトは `SaltString::from_b64` +
   `decode_b64`（`b64_decode`は非推奨）で16バイト復号を検証。
2. peer UIDは Tokio `UnixStream::peer_cred()` + `UCred::uid()` メソッド（socket2変換は不要・廃止）。
3. smoltcp wire は `more_frags()` / `frag_offset()`。
4. `hmac` の `into_bytes()` は `copy_from_slice` で回避済み（コンパイル確認済み）。
5. async closureは通常関数 `pap_send_frame` に置換済み。

Cargo.lock は解決済み（argon2 0.5.3 / password-hash 0.5.0 / base64ct 1.8.3 /
blake2 0.10.6 の4パッケージ追加のみ、既存依存の更新なし）。

### Phase 10b実装（`3640d6d`）

VXLANトランスポート（固定peer/VNI/MAC検証・可変送信元ポート許容）、
Routerへの `Route::Vxlan` 追加（明示ルート障害時のNATフォールバック禁止）、
TTL減算・MTU/DF処理（既存ICMPエラー経路）、双方向フロー表
（上限・期限・切断時purge）、新規着信の既定拒否と `ingress_allow` 明示許可、
最小ARP応答を実装。`tests/vxlan_integration.rs` を追加（モックVTEPで
往復＋非ルート先の非漏洩を検証）。実行結果はCIラウンドで確認する。

## 再開点（Soak完了後または外部CI優先）

外部CI（feature-check / dispatchしたメインCI）でコンパイル・試験を優先する。
ローカルでの初回確認手順（Soak完了後・同一ホストの場合）:

```bash
cd /home/makoto/sstp-feature
export CARGO_TARGET_DIR=/home/makoto/feature-target TMPDIR=/home/makoto/feature-tmp
mkdir -p "$CARGO_TARGET_DIR" "$TMPDIR"
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets --features fault-injection -- -D warnings
cargo clippy --locked --all-targets --features insecure-debug-pap -- -D warnings
cargo test --locked --lib -- --test-threads=2
cargo test --locked --test pap_auth --test saslauthd_mock --test vxlan_integration
cargo test --locked 2>&1 | tee "$HOME/feature-host.log"   # teeの失敗を見落とさないこと
cargo test --locked --features fault-injection --test fault_injection -- --test-threads=1
cargo test --locked --target x86_64-unknown-linux-musl -- --test-threads=2
cargo build --locked --release --target x86_64-unknown-linux-musl   # 静的リンク確認
# 合格後: OCI run-all + G/H
```

## 試験ステータス（T32〜T45）

| ID | 状態 | 根拠 |
|---|---|---|
| T32 PAPフレーム/交渉 | PASS | ppp単体＋pap_auth統合（CI） |
| T33 ゼロHLAK/CB | PASS | pap_auth（正しいMACでIPCP到達）＋既存CHAP回帰（メインCI） |
| T34 Argon2id/PHC | PASS | auth単体（往復・誤パスワード・プロファイル拒否）＋users検証 |
| T35 CLI/init | PASS | NT経路に加えArgon2idのPTY生成・検証・init生成物・check-configをcli_ptyで試験 |
| T36 並列制限 | PASS | max_parallel=1飽和拒否（pap_argon2_busy_rejects_second）に加え、検証中切断後もpermit保持され遅延成功はセッションを復活させないこと（pap_argon2_permit_held_after_disconnect_then_released）、同一資格情報再送が再利用されArgon2idを再実行しないこと（full_pap_auth_to_ipcpの再送タイミング検証）を実測 |
| T37 平文デバッグ隔離 | PASS | release（feature有無とも拒否）をCIステップで実証。loopback強制は設定＋listener両検証。2026-12-15にmusl release実バイナリ（SHA `1f5c93e5…`、HEAD `04ccb4b`）で `pap_debug_plaintext` 設定のcheck-config/serve両拒否を再確認 |
| T38 saslauthd wire/peer | PASS（モック） | saslauthd_mock（OK/NO/UID不一致で無送信/欠落） |
| T39 実saslauthd相互運用 | PASS | GitHub-hosted CI（sasl2-bin 2.1.28、PAM、peer UID=rootで検証、停止/再起動含む） |
| T40 VXLAN codec | PASS | vxlan単体（既知フレーム・拒否系・ARP） |
| T41 VXLAN実通信 | PASS | モックVTEP統合＋実カーネルVTEP（UDP/TCP/ICMP Echo/ARP解決をCI real-vxlanで確認） |
| T42 VXLAN ACL/フロー | PARTIAL | ingress既定拒否/明示許可（宛先ポート含む）・deny優先・上限128・不正フレーム群（誤MAC/VNI/フラグメント/TTL/チェックサム/MTU超過）をモックVTEP試験で検証。フロー期限切れのpurge・世代更新・他セッション奪取拒否を単体試験で追加検証（passthrough: expired_flows_purged_and_cap_recovered等）。実通信での期限切れ到達と全体上限4096の直接検証は未実施 |
| T43 musl/scratch | PASS | musl release SHA-256 `1f5c93e5eccb240810216b52980296ef9f2c9a92a697670ec022be21d4ab9abf`（HEAD `04ccb4b`、PT_INTERP/DT_NEEDEDなし）。OCI run-all通し実行 rc=0（証跡 `/tmp/opencode/sstp-oci-results/20261215073230`、preflight15/build7/smoke13/network15/integration7/icmp16/throughput2/tls-reload7/pap4/sasl6/vxlan4 = 全PASS・fail/blocked 0)。G/H含む |
| T44 Windows実機 | BLOCKED | 実機なし |
| T45 長時間/追加機能Soak | PARTIAL | 従来240s短SoakはMS-CHAPv2経路のみ（新機能の証跡にしない）。新機能用 `tests/feature-soak.sh`（PAP/Argon2id・saslauthd mock・VXLAN統合の反復）とCIジョブ `feature-short-soak` を追加しローカル70sで4反復PASS、CI run `49413386225` で初回PASS（240s）。長時間Soak試行1（3600s設定、2466sで129反復中128成功後に `pap_argon2_busy_rejects_second` がテスト側5秒読取タイムアウト超過で失敗。製品コードの失敗ではなく負荷下の試験タイミング問題として記録し `fe56fe0` で30秒へ緩和＋Soak直列化）。修正後900s検証Soakは34反復・失敗0でPASS（910s）。3600s再試行（試行2）は135反復・失敗0・3617sでPASS（証跡 `/tmp/opencode/feature-soak-long2/feature-soak.log`）。24時間級の追加機能SoakはNOT RUN。旧Soak run2（対象 `a4d4548`）は新機能の証跡に流用しない。実クラスタ・物理VTEP・独立性能は未検証 |

## 未解決事項

- Phase 9b: 実saslauthd相互運用（パッケージのある環境が必要）とOCI共有ソケット実証。
- Phase 10c残: 実Linux VTEPはCIで検証済み。物理スイッチ/実クラスタでの検証は未実施。
- Phase 11: Windows実機・独立iperf3・K8s実クラスタ・長時間試験（未検証）。
- T42/T45のPARTIAL項目（VXLAN実通信での期限切れ到達・全体上限の直接検証、長時間の追加機能Soak）。

---
# 【新環境再開完了 2026-12-12】OCI試験基盤完成・次はPhase 7a-3c

> **この節が最新状態。以下は履歴として保持。**
> 新環境（host `mail`, Debian 13, uid 1000, subuid `200000:65536`）で中断地点から再開し完了した。
> 詳細は `docs/oci-test-results.md` の「新環境での再実行」節、`docs/oci-test-environment.md` の「新環境（現行）」節。

- 管理者設定: `makoto:200000:65536`（subuid/subgid）+ `podman system migrate` 済み。旧環境のUID/GID・sysctlは流用していない（ホスト `ping_group_range` は当該ホスト実効値 `0 2147483647`、リグは変更しない）。本ホストはメールサーバーと共存し、ホスト側sysctl・ルーティング・ファイアウォール・既存サービスは無変更。sudo/rootful/追加Capabilityは未使用。
- Rust 1.100.1 を rustup で導入（移行時未導入だった）。フレッシュリビルド musl バイナリ SHA-256 `23745b50…`（7,504,384 bytes、static-pie）。`deploy/stage/` の旧バイナリは現行ソースと不一致のため未使用。
- OCI試験: 個別 A15/B7/C13/D15/E7/F16 = **73 PASS / 0 FAIL / 0 BLOCKED**。`run-all.sh` 通し実行も全フェーズ exit=0（旧環境で未完了だった項目を解消）。two-client は個別+通し+繰り返し3回+フレッシュバイナリで **6回連続PASS**、残存コンテナ/ネットワークなし。
- 全回帰: fmt PASS / host `cargo test` 直列 **325 PASS** / musl直列 **325 PASS** / fault-injection **9 PASS** / phase0 11/11・phase1 3/3。
- 残課題（未修正・成功扱いしない）: 並行 `cargo test` の `gateway_invalid_pkt` 作業ディレクトリ競合（直列ではPASS）も記録済み。
- **Phase 7a-3c 着手済み（2026-12-12）**: clippy残件を修正（製品側は `src/usernet.rs` の同値lint修正2件＋既存様式の `too_many_arguments` 許可2件、残りはテスト側の同値修正）。`cargo clippy --locked --all-targets -- -D warnings` が default / fault-injection 両構成でクリーン化。影響範囲テスト（gateway系・keepalive・stability・usernet/tcp/udpフロー・oci_client）直列PASS。フレッシュリビルド SHA-256 `fc0980af…`。
- 資源直接計測（アイドル）: serve単独で RSS 6,244 kB / threads 7 / FD 10（当該ホスト6コア構成。SIGINTで正常終了 exit=0）。スループット詳細計測・24h長時間運転は CI `soak.yml`（Self-hosted）および後続作業で実施する。
- **Phase 7a-3c 続き（2026-12-13）**: ハーネス並行競合を修正（5ファイルへ一意ディレクトリ）し、既定並行の全回帰 host/musl 各325 PASS・clippy両構成クリーン・OCI run-all全フェーズPASS・musl SHA `fc0980af…` を再確認。スループット実測（外部TCP 0.027 MiB/s＝スクリプト方式律速、gateway内TCP 約0.83 MiB/s、外部UDP 973 datagrams/s・1.11 MiB/sで損失なし）。同時接続資源計測: 8セッションで RSS +279kB/件・FD +1/件、切断後はFDベースラインへ完全回収・IP再利用確認。TLS T31はコンテナ相当（Phase G `tls-reload-test.sh` 7/7 PASS、実K8sはBLOCKED）。24h Soakは `tests/soak-local.sh`（systemd-runで MemoryMax512M/CPUQuota25%/Nice19、150秒スモークPASS）を準備済み、24h実績は未取得。
- **TCP性能検証の確定（2026-12-13）**: 旧0.027 MiB/sは製品値として扱わない。piggyback方式は限定測定、真のバルク性能は未検証、製品ボトルネック不存在とは断定しない。TCP_NODELAYは別バイナリA/Bで効果なしを実証し製品既定動作は変更せず（パッチはrevert済み、`src/`無変更）。独立クライアント(iperf3)性能試験は手順を `docs/PERFORMANCE_TEST.md` に整備し本ホストではBLOCKED。Soakは実行中で中間集計はRSS安定・FD不変・TLS失敗0（`tests/soak_aggregate.py` で完了後最終集計・証跡保存）。
- **Soak最終記録（2026-12-13）**: 24h Soakは約12時間01分で中止（証跡先tmpfs満杯によるドライバ終了、製品異常なし）。**24h PASSとは判定しない。** 証跡は `/home/makoto/soak-archive/20261213023905/` へ保全済み（RSS安定・FD不変・TLS失敗0）。再実施は修正済み `tests/soak-local.sh`（ディスク保存）を使用する。
- **master統合前レビュー完了（最終HEAD回帰全PASS）**: 差分は製品lint4行＋試験/文書のみ、秘密・生成物混入なし、NODELAY残存なし、AGENDA/AGENTS不変。統合可否は条件付き可（`test.sh` の扱いと「24h証跡なし」を承認者が判断）とし、**統合操作は未実施（承認待ち）**。
- **master統合完了（2026-12-13）**: 統合前 master `9348f5a` → `handoff/oci-20261212` `a4d4548` をfast-forward統合しpush済み（両ブランチ一致）。統合前整理として移行メモ `test.sh` を削除（参照なし・内容は本書等へ移管済み）。統合後masterで最終回帰を実施し全PASS（host/musl各325、fault-injection 9、OCI run-all、Phase G/H）。
- **24h Soak再実施中（run2）**: 統合後master `a4d4548` から生成したバイナリ（SHA-256 `f3f12f94…`、musl release、別ターゲットでビルド）を使用。証跡はディスク側 `/home/makoto/sstp-soak-results/run2/`、開始時空き容量約52.8GBを記録しサンプル毎に監視。**完了判定は24時間経過後に最終集計（`tests/soak_aggregate.py --archive`）で行う。** 前回12時間01分の中止証跡は `/home/makoto/soak-archive/20261213023905/` に保全（上書きしていない）。
- **Phase 7a-3cクローズ承認（2026-12-13）**: master `f0f3762` を開発基準として確定。Soak対象 `a4d4548` との差分は文書のみ（`docs/HANDOFF.md`・`docs/oci-test-results.md`、製品コード差分なし）であることを確認済み。Soak run2は実行中のため判定保留（完了後に最終集計を報告する）。前回12時間01分の証跡は `/home/makoto/soak-archive/20261213023905/` に独立した部分試験結果として維持する。未追跡の `deploy/stage/` は統合対象外として残置する。v0.1の正式完成宣言・リリースタグは行わない。未検証事項（Windows実機、独立クライアントiperf3、K8s実クラスタ、pasta/slirp固有性能、Soak完遂）は引き続き維持する。
- **次工程: Soak run2完了後の最終集計、独立クライアント環境でのiperf3実測、Phase 5/6残（Windows実機BLOCKED）。** 以下は 2026-12-04〜05 の旧Handoff（履歴として保持）。

---
# 【移行Handoff 2026-12-12】開発ホスト移行による緊急中断・10.4

> 以下は移行時点の記録（履歴）。目的は実装完遂ではなく「別環境から安全に再開できる状態」を作ること。

## 概要

- 作業目的: rootless OCI（Podman）試験基盤の開発・検証（`tests/oci/`）と結果記録。
- 開発開始時 commit: `9348f5abdf794b02b664676a071fb62349440d9b`（= 中断時点 HEAD、master と同期、追跡ファイルに変更なし）。
- 中断理由: 現開発ホスト（RAM 約1GiB / Swap 2GiB）がメモリ不足でアボート頻発。移行指示により実装・ビルド・試験を即時中断。なお作業中ホストが再起動した痕跡あり（`uptime` 4分を確認、後述 ping_group_range の相違と整合）。
- 中断時対応: 残存していた前セッションの `cargo fmt --check` および実行中 `tests/oci/run-all.sh` ツリーを終了し、本作業生成の試験専用コンテナ `sstp-oci-*` を全て除去済み（`podman system prune` 等は未使用、既存イメージ/ボリューム/ネットワークへ干渉なし）。sysctl・ファイアウォール・ルーティングも変更していない。

## 実装状況

- 製品コード `src/` は**無変更**。未コミット作業は全て未追跡の新規ファイルのみ:
  - `tests/oci/`（`lib.sh`, `preflight.sh`, `build-image.sh`, `smoke-test.sh`, `network-test.sh`, `icmp-test.sh`, `integration-test.sh`, `run-all.sh`, `echo_server.py`, `net_client.py`, `README.md`）— rootless Podman 上のフェーズ別試験リグ。
  - `tests/oci_client.rs` — コンテナ内製品に対する Rust スクリプトクライアント（VPN経由 TCP/UDP/DNS、2端末間通信、ACL）。
  - `docs/oci-test-environment.md` / `docs/oci-test-results.md` — 環境前提とフェーズ別結果（詳細は各文書）。
  - `test.sh` — 旧・別VPS移行プロンプトメモ（秘密情報なし）。そのまま保存。
- 既知の不具合: `run-all.sh` 通し実行の初回に `integration/two-client` が1回失敗（セッション登録前の送信競合をハーネス再送リトライで解消、製品欠陥ではないと記録）。修正後の通し実行は未完了（下記）。
- 仕様上の未確定事項は従来どおり `AGENTS.md` §14。新環境では Phase 7a-3c から再開（旧Handoff参照）。

## 試験状況（本セッションでは再実行していない＝PASSとしない）

- 個別フェーズ A〜F は **PASS 73 / FAIL 0 / BLOCKED 0** と `docs/oci-test-results.md` に前セッションが記録（preflight 15, build-image 7, smoke 13, network 15, integration 7, icmp 16）。
- `bash tests/oci/run-all.sh` の通し実行: **ABORTED / NOT RUN（完了まで未実行）**。初回は上記 two-client の1回FAIL後ハーネス修正済みと言記録はあるが、修正後の最終結果は記録されず、実行中だった再実行を移行指示で停止した。したがって通し実行の PASS は主張しない。
- NOT RUN/BLOCKED: `sstpc`+`pppd` OCI内（TUN/特権が必要）、Windows実機、Kubernetes実クラスタ、init existingモード（OCI）、証明書ホットリロード長期（OCI）。詳細は `docs/oci-test-results.md` 末尾表。
- 全体回帰（`cargo test` 等）・musl再ビルドは本移行作業では未実行（NOT RUN）。
- アボート状況: ホストRAM約1GiBで作業中アボートが頻発し、ホスト再起動（uptime 4分を観測）も発生。残存 `cargo fmt`（D状態）を見つけて終了させた。

## OCI環境情報（旧ホスト実測。数値は自動適用しないこと）

- Podman 4.9.3（rootless=true、NetworkBackend=netavark）、OCIランタイム crun 1.14.1（runcなし）。
- pasta / slirp4netns 導入済み（slirp4netns 1.2.1 と記録）。
- UID/GID: 実行ユーザー `makoto` 1002:1002（旧ホスト固有。新環境のUIDが異なることは前提としてよい）。subuid/subgid `231072:65536`、container 65532 → host 296603。
- Capability剥奪確認済み: `--cap-drop=ALL`、pid1 の CapPrm/CapEff/CapBnd=0、NoNewPrivs=1、ReadonlyRootfs=true。
- ICMP: 両backend（pasta/slirp4netns）で許可range時に Ping Socket生成＋実Echo Reply、不許可時に permission denied を確認（Phase A/F、詳細は結果文書の行列参照）。
- ホスト `net.ipv4.ping_group_range`: 本日 earlier には `1002 1002`（一時設定）だったが、再起動後の移行作業時実測は **`1 0`** であった。**1002 は旧ホストのUIDであり、新環境へ固定値として自動適用してはならない。** 新環境では管理者がその環境の実行UIDに合わせて設定し、リグは読戻し値と実際のソケット成否で判定する（`tests/oci/lib.sh` 参照）。
- イメージ（Git外・ローカルのみ、新環境では再生成）: `localhost/sstp-usernet:test` ID `cfe1e4ae…`、`alpine:latest`、`python:3-alpine` は浮動タグ（記録digestと現物IDに差異が出得る。再実行時はdigestを記録し、固定を推奨）。
- 生成・起動手順と再実行: `bash tests/oci/run-all.sh`（個別: `tests/oci/{preflight,build-image,smoke-test,network-test,integration-test,icmp-test}.sh`、`SSTP_BUILD=1` で再ビルド）。設定ディレクトリの渡し方・権限モデル（`podman unshare chown`）は `docs/oci-test-environment.md` 必読。

## Git外で移行が必要なもの

- `deploy/stage/`（静的バイナリ 7,475,552 bytes、SHA-256 `c483569b09a852a6cf067fb8d6128b6dc0e2601e5ae2a4c4ad9c1f81f9a162c5`、BUILD-INFO は旧commit `e7824f1` 時点のビルド）— **Gitには含めていない**（大容量ビルド成果物）。必要なら別手段で移送するか新環境で再ビルドする。
- `target/`（約3GiB）— Git外。再ビルド可能、移行不要。
- Podmanイメージ・試験用一時設定はリグが実行時に生成するため移行不要。証跡として必要な結果は `docs/oci-test-results.md` に記録され、このブランチに含まれる。

## 次の環境での再開手順（優先順）

1. `git fetch origin && git checkout handoff/oci-20261212` し、本節と `docs/oci-test-environment.md`、`docs/oci-test-results.md`、`AGENTS.md`、`docs/PROGRESS.md`、`docs/TEST_MATRIX.md` を読む。master (`9348f5a`) には製品コードの未コミット変更はないため、やり直しは不要。
2. 新環境を調査する（RAM/CPU、Podman rootless 可否、crun、pasta/slirp4netns、`ping_group_range` の実効値）。ping_group_range は新UIDに合わせ管理者が設定し、1002 をコピーしない。
3. 低メモリ前提で順次実行する: `bash tests/oci/preflight.sh` → `build-image.sh` → 個別フェーズ → 最後に `bash tests/oci/run-all.sh` を通しで完了させ、結果を `docs/oci-test-results.md` に確定記録する（現在は通し未完了が最大の未検証事項）。
4. OCI試験が確定したら、旧Handoff の Phase 7a-3c（資源直接計測・長時間運転・TLS運用品質残修正）へ戻る。全回帰・musl完全静的ビルドは低メモリ環境では GitHub Actions への移管を検討（`test.sh` メモ参照）し、試験要件・安全性は弱めない。

---

# sstp-usernet — 開発引き継ぎ文書 (HANDOFF)

- 作成: 2026-12-04（第1開発セッション終了時）
- 更新: 2026-12-05（Phase 7a-3b-1 完了。基準コミット **cc39e0487b02d3360f38f52c114d9fe90ffcb463**）
- 対象: v0.1（`AGENTS.md`）。**v0.1 は未完了**。
- 次: **Phase 7a-3c（資源直接計測・長時間運転・TLS運用品質残修正）から再開する。**（その後 Phase 5/6）
- 前提: この文書は、新規エージェントが**過去の会話履歴なし**で開発を再開できるようにする。まず §1〜§3 で全体像、§6 で環境とコマンド、§8 で次工程を把握する。

> 本プロジェクトは **Linux 上で非特権・完全ユーザーモードの SSTP VPN サーバ**である。多機能化ではなく、Windows 標準 SSTP クライアントが接続でき、仮想 IPv4 内で端末間通信と外部 TCP/UDP 中継（ユーザーモード NAT）と（利用可能なら）ICMP Echo 中継だけを、安全に実現する。

## 1. 設計原則（不変条件）

- **上位文書**: `AGENDA.md`（理念）と `AGENTS.md`（v0.1 仕様・試験・完成判定）。**両者は変更禁止**。矛盾時は記録して人間の判断を求める。
- **非特権・単一静的バイナリ**: Rust + musl 完全静的リンク。TUN/TAP・カーネル PPP・pppd・Raw Socket・特権・追加 Capability 不要。設定・秘密は外部ファイル。
- **upstream 無改変**: 独自 TLS/暗号/TCP-IP スタック禁止。既存ライブラリを無改変で利用。
- **自作コードは `#![forbid(unsafe_code)]`**。入力は全て信頼できない。panic・過大割当・無期限処理を避ける。
- 優先順位: 安全性・正しさ > 可搬性 > 単純性 > 性能。
- **秘密情報（本番パスワード、NTハッシュ、秘密鍵、APIキー、トークン）は絶対に記録・出力しない。**

## 2. アーキテクチャとタスク所有構造

データフロー（外部宛て）:
```
Windows SSTP client
  -> TCP/TLS (rustls)
  -> HTTP SSTP_DUPLEX_POST (sstp.rs)
  -> SSTP control/data (sstp.rs)
  -> PPP LCP/IPCP/CHAP (ppp.rs, mschapv2.rs, mppe.rs, crypto_binding.rs)
  -> SessionGate (session.rs)  [認証∧CB∧LCP∧IPCP∧IP予約∧!closing]
  -> Router (router.rs)  [内部L3 or 外部分類 Route{Internal,External,Dropped}]
  -> Usernet (usernet.rs)  [netstack-smoltcp -> OS TCP/UDP]
  -> OS sockets
```

タスク所有構造（R07b2〜R08b-2a で確立、Phase 7a-1b/1c/1d で強化）:
- **サーバ側**: 単一 `supervisor()` が 1 つの `JoinSet<u64>` と `task_to_session: HashMap<task::Id,u64>` で全接続タスクを所有。select に `join_next_with_id()`（`if !set.is_empty()` で busy loop 回避）を置き常時回収。正常終了は `Ok((task_id,session_id))` で meta 除去、panic/abort は `Err(JoinError).id()` と `task_to_session` で SessionMeta を回収。停止は accept 停止→全 session に closing+notify→`SHUTDOWN_GRACE`(9s) で `join_next` ドレイン。期限超過時は `abort_all()` 後、**`SUPERVISOR_ABORT_GRACE`(2s) 以内で `join_next` により回収確認**し、未確認は `tracing::error!` で明示（正常回収と混同しない）。親子期限は worst-case セッション teardown(8s) を親が超えるよう導出で整合。`ServerHandle` は `Drop` で abort、`shutdown()/wait()` は take した `JoinHandle` を `AbortOnDrop` で包み await 中キャンセルでも supervisor を abort（detach 防止）、`SUPERVISOR_HARD`(12s) 期限付き。`SUPERVISOR_HARD` 超過後の supervisor/reloader abort join に `SUPERVISOR_ABORT_JOIN_GRACE`(2s) を適用（無期限待機なし）。
- **セッション側 (`Usernet`)**: `watch` 協調停止を全マネージャへ配布。トップは `JoinSet<bool>`。base タスクは `spawn_base` で `AssertUnwindSafe(fut).catch_unwind()` に包み、clean を `true`、異常終了・panic を `false` として返し、非 clean は `fatal` チャンネルでも通知。各マネージャは停止時に自らの子 `JoinSet` を `abort_and_join`（全回収確認時のみ `true`）してから return。`Usernet::shutdown` は各マネージャの `bool` を集約し `all_clean && !forced` の時のみ `true`。`shutdown_all_clean`/`shutdown_forced` を `self` に保持し、協調ドレイン中の失敗結果・強制フェーズがキャンセルで失われない（再呼び出しで再開）。`shutdown_result: Option<bool>` で初回結果を保持。
- **PPP writer**: `AbortOnDrop<JoinHandle>` で親タスクのキャンセル・panic 時も writer を abort。`WRITE_TIMEOUT`（10s）で write/flush に期限。`run_session` の select が writer 完了を監視（`writer_finished` フラグ）。通常データ（data キュー）と終了制御フレーム（term キュー: CallDisconnectAck/CallAbort/LCP TerminateAck）を**別キュー**に分離。`writer_loop` は `biased` select で term を優先（満杯 data キューに非阻害）、Gate 失効後は未送信通常データを破棄、term は常に送信後 writer 終了（後続フレーム非連結）、書込エラー/期限切れは `Err` で writer 終了し接続閉鎖（不完全フレームへの連結なし）。SSTP キープアライブ（Hello Timer）を select に追加。
- **終了順序（run_session）**: ① `gate.close()` ② `drop(reg)` ③ `nat.shutdown(2s)`（未確認は debug ログ）④ writer を 2s 期限で停止・回収（abort 後 join も `WRITER_ABORT_JOIN_GRACE` で有限）⑤ `drop(reservation)`。各段有界。
- **TCP (R07c)**: セッション単位 `Semaphore(max_tcp_per_client)` を `try_acquire_owned` で非ブロッキング取得、`OwnedSemaphorePermit` を中継タスクが RAII 保持。`tcp_conn` の接続期限は `limits.connect_timeout_sec`、個別フロー失敗でセッション全体は終了しない。
- **UDP (R07d/R08b-2a)**: 1 フロー = 1 OS UDP ソケット＋1 所有タスク（並行 recv なし）。キー `(client src, external dst)`。`task_to_flow` で世代チェック付き retire。Full＝当該データグラム破棄（フロー維持）/Closed＝フロー終了。`max_udp_per_client` は同時フロー上限。

主要ファイル責務:
- `src/serve.rs`: TCP 待受・TLS accept・HTTP・SSTP CallConnect・PPP ネゴシエーション・`run_session`・Router/Usernet 結合・`supervisor`/`ServerHandle`・`MruSet`/`FaultFlags` 配線。
- `src/session.rs`: `SessionGate`（転送許可の論理積・共有 closing）、`IpAllocator`、`SessionRegistry`（ユーザー/IP 一意、`Reservation` RAII）。
- `src/router.rs`: 仮想 IPv4 L3 転送。送信元詐称拒否、IPv4/checksum/TTL/frag 検証、`Route{Internal,External,Dropped}`、client_to_client、ルーター自身 ICMP Echo、TTL 減算+checksum 更新、未割当/予約 dst の外部流出防止、セッション毎 `recv_mru` の入/出検証、`SSTP_MAX_IPV4=4089`。**Phase 7a-2a/2b/3b-1**: TTL 満了→Time Exceeded、DF+宛先 recv_mru 超過→Frag Needed(Next-Hop MTU)、エラー応答抑止、レート制限、宛先 0.0.0.0/特殊アドレス拒否、送信元 gate 検査。
- `src/acl.rs`: 外部宛先 ACL（loopback/link-local/unspecified/broadcast/multicast/仮想サブネット/server_ip 常時禁止、`NEVER_RELAY_RANGES` 常時拒否、`PRIVATE_RANGES` は明示 allow、deny_cidrs 優先、allow_public=グローバルユニキャストのみ）。
- `src/usernet.rs`: セッション単位 netstack-smoltcp。TCP Semaphore・UDP フローテーブル・外部中継・応答を raw IPv4 で返す。`fatal` 伝播・`task_to_flow`・`catch_unwind`・Full/Closed・`shutdown_result`。**Phase 7a-1d/2a/2b**: 入力・応答配送・外部ソケット生成直前・ICMP Reply 配送前に gate 検査、外部 Identifier を socket2 `local_addr` で取得し `verify_icmp_reply` で照合、Reply 配送前に絶対期限再確認。
- `src/sstp.rs`: HTTP ヘッド解析、SSTP 4B ヘッダ+制御/データパケット、属性、Crypto Binding 検証。
- `src/ppp.rs`: PPP フレーミング（LCP/IPCP/CHAP）。
- `src/tls.rs`: 証明書読込・検証・世代交換・ホットリロード（内容 SHA-256 比較、失敗時旧世代維持、接続毎 `is_valid_at`）。
- `src/config.rs`: 設定スキーマ・検証（`is_unicast_host` で仮想IP共通検証、pool 禁止範囲交差、各種上限）。
- `src/init.rs`: 対話式初期設定（既定値・必須1ユーザー・test/existing 証明書・上書き防止・最小権限・最終確認 yes/no・EOF 拒否）。
- `src/poc_phase1.rs`: Phase 1 PoC（生 IPv4 TCP/UDP 中継、Ping Socket）。
- 他: `auth.rs`(NTハッシュ), `mschapv2.rs`, `mppe.rs`, `crypto_binding.rs`, `phase0.rs`。

パケット境界（重要）:
- SSTP wire = 4B SSTP ヘッダ + PPP フレーム。PPP フレーム = 2B Protocol Field + IPv4 パケット。
- `sstp::parse_frame()` は PPP フレーム（Protocol Field 込み）を返す。`ppp::split()` は 2B Protocol Field を除去し IPv4 を返す。
- netstack-smoltcp は生 IPv4 を要求。`nat.inject` には `ppp[2..]`（Protocol Field 除去済み）を渡す。
- netstack TCP API: `local` = VPN クライアント、`remote` = 外部接続先。ACL/connect には `remote` を使う。
- IPv4 実効上限 = 4095 − 4(SSTP) − 2(PPP) = **4089**（`router::SSTP_MAX_IPV4`）。

## 3. 現在の実装状況（PASS / PENDING / BLOCKED）

凡例: 実装済/単体試験済/実通信試験済/部分実装/未実装/FAIL/BLOCKED。

- ビルド・静的リンク: **PASS**（musl static-pie, no PT_INTERP/DT_NEEDED, 実測済）。
- Phase 0/1 PoC: **PASS**（`phase0-selftest` 11/11, `phase1-poc` 3/3）。
- MS-CHAPv2/MPPE/Crypto Binding: **PASS**（RFC 2759/3079, MS-SSTP ベクタ）。
- TLS ホットリロード: **PASS**（世代交換・失敗維持・期限切れ新規拒否・実 TCP/UDP 継続・認証中更新で A の CB・片側/消失/不一致・rename/symlink/同一mtime・監視品質、T24/T27/T28/T29/T30）。
- `init`/`check-config`/`hash-password`: **PASS（自動PTY）**（`tests/cli_pty.rs` 15件）。
- SSTP HTTP/パケット・PPP LCP/IPCP/CHAP: **PASS**。
- 仮想ルーター（内部 L3・双方向 MRU・TTL/MTU/DF ICMP エラー）: **PASS**（router 単体＋2セッション実転送）。
- 外部 TCP/UDP 中継（フロー上限・枠再利用・FIN/half-close/connect timeout）: **PASS**。
- セッション終了・全タスク所有権: **PASS（部分）** — supervisor 常時回収・JoinError メタ回収・base 異常/panic 伝播・`ServerHandle` キャンセル安全・`Usernet::shutdown` の回収結果伝播とキャンセル安全性・Writer 別キュー・SessionGate データパス全境界適用を実証。**PENDING**: トキオタスク数の直接計測、ライタ書込停止の直接試験、回収未確認の決定的 fault（§9）。
- SSTP/PPP 制御・認証試行制限・未認証接続数制限: **PASS**。
- fuzzing（T11）: **PASS（smoke fuzz＋境界値）** — `tests/fuzz_smoke.rs` 7件＋各パーサ単体 fuzz（実本番パーサ, 固定 seed, 各12,000反復, panic検出）。本来の coverage-guided fuzzing は nightly 無し・offline で **BLOCKED**。
- 外部 ICMP Echo: **PASS（実装済、実疎通 BLOCKED）**（実 Ping Socket は `ping_group_range` 空で BLOCKED）。
- Windows 標準クライアント相互運用: **BLOCKED**（Windows 実機なし）。
- コンテナ試験: **BLOCKED**（ランタイムなし）。
- Ping Socket 実疎通: **BLOCKED**（`ping_group_range` 空）。

## 4. 既知の残課題（PENDING/BLOCKED、削除しない）

- **全タスク終了の厳密検証**: 構造的担保＋fault-injection で主要異常を実証済。残: トキオタスク数の直接計測、ライタ書込停止の直接試験、回収未確認（unconfirmed reaping）の決定的 fault（unabortable タスクは current-thread runtime で deadlock するため構造実装＋`tracing::error!` で担保）。
- **write/flush 期限・異常終了通知**: `WRITE_TIMEOUT`（10s）と writer 完了監視は実装済。個別の write/flush タイムアウト種別と異常終了の明示通知、ライタ書込停止の直接試験は未整備。
- **SessionGate 失効後の通常データ配送停止**: R08c-1/1d で大部分実装、完全版は未。
- **ICMP 外部 Identifier 照合**: Phase 7a-2a で照合追加。実 Ping Socket 疎通は BLOCKED。
- **FD リーク試験（`repeated_reconnect_does_not_leak_fds_or_ips`）は簡易試験**であり、完全な資源回収証明ではない。
- **本来の coverage-guided fuzzing**: cargo-fuzz/libFuzzer は nightly 必要・offline で BLOCKED。
- **実 Kubernetes クラスタ試験**: ランタイムなしで BLOCKED。
- **Phase 5**: **PASS**（独立 sstpc+pppd で TLS/CHAP/CB/IPCP・内部ping・外部UDP/TCP・2端末間通信・非特権 scratch コンテナ実通信、CI run `47581767175`）。**Phase 6**（Windows 実機 2 台）は **BLOCKED**（Windows 実機なし、手順は AGENTS §7.5／`docs/PHASE5.md`）。
- **TLS 残試験**: 実クライアント A/B 分離の完全版は PENDING（主要部 PASS）。
- **OCI 化・長時間運転・資源直接計測**: 未着手（Phase 7a-3c 以降）。

## 5. 失敗した実装と教訓（UDP フローテーブル）

- **試した方式**: `(src,dst)` キーに `HashMap<_, UdpFlow{sock:Arc<OsUdp>, last}>`、同一フローで OS UDP ソケット再利用、データグラム毎に `udp_flow` タスクを spawn し**共有 sock で send/recv**。
- **失敗**: 同一 `Arc<OsUdp>` に複数タスクが並行 recv し、応答の関連付け/順序が崩れた（単一データグラムも回帰）。
- **revert**: 動作版 `af393a4:src/usernet.rs`（データグラム毎ソケット）を復元。
- **再実装時の注意**: フロー毎に単一 reader タスクで送受信を直列化。共有 sock への並行 recv を避ける。ソケット再利用時は connect を維持し応答元検証をフロー単位で。回帰前に単一データグラム試験を先に通す。
- **R07d で解決**: 単一の所有タスク（単一 reader）で直列化し並行 recv を排除、`udp_*` 5試験で回帰なしを確認。

## 6. 開発環境・ビルド・試験・静的リンク検証

### 6.1 移行先環境（新規VPS、2026-12-05 移行）

- OS: **Ubuntu 24.04 系、x86_64**
- 物理RAM: **約 1 GiB**（低メモリ）
- Swap: **2 GiB**
- ディスク空き: **約 24.5 GiB**
- Rust: **1.100.1**（`rust-toolchain.toml` 固定）
- musl ターゲット `x86_64-unknown-linux-musl` 導入済み
- OpenCode: **v2.4.5**
- GitHub 認証・リポジトリ取得済み（`origin` = GitHub）

**低メモリ環境の設定（済み、セッション環境変数）**:
```
CARGO_BUILD_JOBS=1
CMAKE_BUILD_PARALLEL_LEVEL=1
RUST_TEST_THREADS=1
CARGO_PROFILE_DEV_DEBUG=0
CARGO_PROFILE_TEST_DEBUG=0
```

**リポジトリ管理のビルド設定（`/.cargo/config.toml`、追加済み）**:
- `[target.x86_64-unknown-linux-musl] linker = "musl-gcc"` と
  `CC_x86_64_unknown_linux_musl` / `AR_x86_64_unknown_linux_musl` をコミット。
  musl 静的リンクが新規チェックアウト（新VPS・CI・コンテナ）で再現可能。
  host (gnu) ビルドには影響しない。

**外部実通信用 IPv4 の解決（`tests/common/mod.rs::egress_ipv4_opt()`、追加済み）**:
- テストコードに新VPS固有のIPをハードコードしない。解決順:
  1. `SSTP_TEST_EGRESS_IP`（明示指定）が設定されていれば、IPv4として妥当かつ
     **通信先として使用可能**（bind 可能＋同一ホストから self-connect で到達可能）を
     検証して使用。明示値が不正/使用不能なら**設定エラーとして FAIL**（panic）。
  2. 未設定なら非ループバックの主 outbound IPv4 を UDP `connect()`（パケット非送信、
     TEST-NET-3 203.0.113.1 宛）で自動検出し、**通信先として使用可能**を検証。
- **自動検出不能時のみ `None` を返し、各テストは `BLOCKED:` を出力して return する**
  （環境要因で実行不能＝BLOCKED であり FAIL ではない）。CI は常に非ループバック IPv4 を
  明示設定するので実通信が本当に走る。明示不正値＝FAIL、自動検出不能＝BLOCKED と区別する。

> **注意（旧環境の値を無条件に引き継がない）**: 旧環境の IP アドレス（例: 外部実通信用の `192.168.3.230`）、パス、Ping Socket 利用可否（`ping_group_range`）は新環境へ**そのまま引き継がない**。新環境で `ip -4 addr` / `cat /proc/sys/net/ipv4/ping_group_range` 等を再確認し、外部実通信試験の宛先 IP は新環境の非ループバック IPv4 を `SSTP_TEST_EGRESS_IP` に設定する。Ping Socket が使えるかは新環境で実測する。

### 6.2 ビルド・試験コマンド

- ビルド（release, musl 静的）: `cargo build --locked --release --target x86_64-unknown-linux-musl`
- host 試験: `cargo test --locked`
- musl 試験: `cargo test --locked --target x86_64-unknown-linux-musl`
- fmt: `cargo fmt --all -- --check`
- clippy: `cargo clippy --locked --all-targets -- -D warnings`（fault-injection 併用: `--features fault-injection`）
- 静的確認: `readelf -lW`（PT_INTERP なし）, `readelf -dW`（DT_NEEDED なし）, `sha256sum`, `file`, `ldd`
- 外部実通信（`SSTP_TEST_EGRESS_IP` 未設定時は非ループバック IPv4 を自動検出）:
  `cargo test --locked --test usernet_integration --test tcp_flow_limit --test udp_flow_limit --test mru_mtu`
  明示指定する場合は `SSTP_TEST_EGRESS_IP=<非ループバックIPv4>` を前置。
- Phase 0/1 PoC: `sstp-usernet phase0-selftest`, `sstp-usernet phase1-poc`
- ネットワーク: 依存は `Cargo.lock` 固定。ネットが使える新環境では `--offline` を外してよいが、依存を変更して回避しない。低メモリのため並列度を上げない。

### 6.3 fault-injection feature（test-only）
本番バイナリに影響しない `#[cfg(feature = "fault-injection")]` フックを試験時のみ有効化。env var でユーザ指定、**単一スレッド**で実行（プロセス-global env）。
```bash
SSTP_TEST_EGRESS_IP=<新環境のIP> \
  cargo test --locked --features fault-injection \
  --test fault_injection -- --test-threads=1
```
- `SSTP_FAULT_PANIC_USER` / `SSTP_FAULT_KILL_RUNNER` / `SSTP_FAULT_PANIC_BASE` / `SSTP_FAULT_PANIC_UDP_WRITER` / `SSTP_FAULT_PANIC_UDP_FLOW` / `SSTP_FAULT_SLOW_WRITER` / `SSTP_FAULT_FAIL_CHILD_RECLAIM` / `SSTP_FAULT_SLOW_SESSION` / `SSTP_FAULT_STALL_WRITER` / `SSTP_FAULT_SLOW_MANAGER`。
- 8試験: `panic_user_is_reaped_and_server_survives`, `runner_death_closes_only_that_session`, `base_panic_closes_only_that_session`, `udp_writer_panic_closes_only_that_session`, `udp_flow_panic_reuses_slot_and_bob_continues`, `udp_response_full_keeps_flow`, `supervisor_aborts_after_deadline_and_confirms_reaping`, `child_reclaim_failure_propagates_without_regression`, `stalled_writer_ends_session_and_bob_continues`（計9試験）。

### 6.4 最新ビルド実測（基準コミット Phase 7a-3b-1 `cc39e04`）
- release バイナリ: `target/x86_64-unknown-linux-musl/release/sstp-usernet`
- サイズ: **7,433,696 bytes**
- SHA-256: **`c1beac088c249f6d5ae5ff4f6517f71d8df24aa43dc32e8e2232a5cc0f4c41f5`**
- 形式: ELF 64-bit LSB pie executable, static-pie linked, stripped
- PT_INTERP: なし / DT_NEEDED: なし
- `phase0-selftest` 11/11・`phase1-poc` 3/3 PASS
- 直近の基準 SHA: Phase 7a-3b `20830fee…fb6` / Phase 7a-3a `d664d820…5ca` / Phase 7a-2a `b61b6489…1fff`

## 6b. GitHub Actions ビルド移管（PASS、run `47529747740`）

移行先（低メモリ VPS）では **ソース編集・軽量検証・実行時試験**を主に担当し、**重いコンパイル・全回帰試験・最終 musl 静的リンク・静的リンク検査・非特権コンテナ試験**を **GitHub Actions** へ移管する。`/.github/workflows/ci.yml` を push して実行し、**7/7 ジョブが PASS**。

- ジョブ:
  - `fmt`: `cargo fmt --all -- --check`
  - `clippy`: `cargo clippy --locked --all-targets -- -D warnings`（default と `--features fault-injection` の2回）
  - `test-host`: `cargo test --locked -- --nocapture`（非ループバック IPv4 を `SSTP_TEST_EGRESS_IP` に明示設定）
  - `test-musl`: `cargo test --locked --target x86_64-unknown-linux-musl -- --nocapture`
  - `fault-injection`: `cargo test --locked --features fault-injection --test fault_injection -- --test-threads=1 --nocapture`
  - `release-musl`: release musl ビルド → `readelf`（PT_INTERP/DT_NEEDED なし）・`file`・`ldd`・`sha256sum`・`phase0-selftest`・`phase1-poc`、バイナリを artifact 保存
  - `container`: `release-musl` の artifact を使い `FROM scratch` イメージをビルドし、`--cap-drop=ALL --security-opt=no-new-privileges --read-only` で `--version`・`phase0-selftest`・`check-config`・**TLSハンドシェイク**を実行（非特権コンテナ試験）
- **厳格BLOCKED判定**: `test-host`/`test-musl`/`fault-injection` は `--nocapture` 出力に `BLOCKED(mandatory):` があればジョブを失敗させる（必須試験のBLOCKEDを成功扱いしない）。任意機能の `BLOCKED(optional):`（Ping Socket実疎通）は失敗させず BLOCKED として記録。
- **TLS接続成功とSSTP VPN実通信成功の区別**: `container` のTLSハンドシェイク成功は「TLS接続成功」として記録。SSTP認証・内部通信・外部TCP/UDPの実通信は Phase 5 独立クライアント（sstpc/pppd）で別途検証する（**未実施**）。
- 低メモリのため `CARGO_BUILD_JOBS=2` / `RUST_TEST_THREADS=2` で並列度を抑える。ローカル VPS の1GiB制約はテスト要件・安全性・仕様の緩和に使わない。
- 秘密情報・APIキー・トークンは CI に設定・記録しない。Ping Socket は `icmp_echo=auto` の縮退を維持し、CI で sysctl 変更・Capability 追加を要求しない。
- 状態: **PASS**（run `47529747740` で 7/7 ジョブ成功。fmt / clippy×2 / test-host / test-musl / fault-injection / release-musl / container）。

## 7. 参照先

- `AGENTS.md` §5.1.1(TLS), §5.2/§5.4(SSTP/Crypto Binding), §6.1〜6.4(NAT/ICMP), §7.1(設定), §8(安全性), §9(フェーズ), §10(試験)
- `src/poc_phase1.rs`（TCP SYN/SYN-ACK/ACK, データ処理, Ping Socket）
- `Cargo.lock` 固定依存（rustls 0.23.48, netstack-smoltcp 0.2.5, smoltcp 0.14.0, socket2 0.6.5, rcgen 0.14.10, tokio 1.54.1 等）
- 試験ファイル: `tests/phase0_link.rs`, `tests/phase1_poc.rs`, `tests/phase2_auth.rs`, `tests/ppp_neg.rs`, `tests/serve_handshake.rs`, `tests/router_integration.rs`, `tests/usernet_integration.rs`, `tests/session_teardown.rs`, `tests/tcp_flow_limit.rs`, `tests/tcp_close.rs`, `tests/mru_mtu.rs`, `tests/teardown_cancel.rs`, `tests/sstp_ppp_control.rs`, `tests/ratelimit.rs`, `tests/tls_generation.rs`, `tests/mru_session.rs`, `tests/icmp_echo.rs`, `tests/fuzz_smoke.rs`, `tests/cli_pty.rs`, `tests/fault_injection.rs`(feature), `tests/udp_flow_limit.rs`（共通ヘルパ `tests/common/mod.rs`）

## 8. 次工程 Phase 7a-3c の作業順序と完成条件

各作業は合格条件を満たすまで次へ進まない。未達は PENDING/BLOCKED として `docs/TEST_MATRIX.md` に記録。T07/T09/T10 は全体を PASS に変更しない（部分PASSのまま、全条件充足時のみ更新）。

1. **CI 構築**: GitHub Actions で fmt/clippy/test（host+musl）/fault-injection/release musl 静的リンク/PT_INTERP・DT_NEEDED・SHA 検証/非特権コンテナ実通信を自動化（§6b、`/.github/workflows/ci.yml`）。**PASS**（run `47529747740`、7/7）。低メモリ設定は CI に反映済み。
2. **資源直接計測**: アイドル RSS、同時接続数とメモリ、TCP/UDP スループット、ICMP 中継遅延・同時要求数、異常切断後の資源回収を実測（T09 のタスク数直接計測・ライタ書込停止の直接試験を含む）。
3. **長時間運転**: 24 時間以上の連続稼働でリーク・FD 増加・世代リーク・性能劣化がないことを確認。
4. **TLS 運用品質残修正**: 実クライアント A/B 分離の完全版、監視の同期 I/O 影響、ログ頻度制限の運用実証。
5. **OCI 配布準備**: scratch 非特権コンテナ、依存監査（cargo audit/deny）、README、SBOM、release ワークフロー。
6. **Phase 5/6**: **Phase 5 は PASS**（独立 sstpc+pppd で TLS/CHAP/CB/IPCP・内部ping・外部UDP/TCP・2端末間通信・非特権 scratch コンテナ実通信、run `47581767175`）。**Phase 6（Windows 実機 2 台）は BLOCKED**（Windows 実機なし、手順は AGENTS §7.5／`docs/PHASE5.md`）。

**完成条件**: host/musl 全回帰、fault-injection、fmt、clippy default/feature、release static-pie（no PT_INTERP/DT_NEEDED）、SHA-256、phase0 11/11・phase1 3/3、README/設定例/ライセンス/試験結果が揃う。実機・ランタイムが無ければ「未検証」として記録し手順を残す。

## 9. 独立レビューによる残課題（未達、削除しない）

- **UDP 応答キュー Full 時の同一 OS ソケット維持の実証**: Full でデータグラムを破棄しても同一 OS ソケットが維持されることを実測（現状は `udp_response_full_keeps_flow` でフロ維持を確認、ソケット同一性までは未）。
- **TCP/UDP 通信稼働中の基盤故障注入**: 確立・通信中のセッションへ base 故障を注入し、該当セッション資源回収と他セッション継続を確認。
- **PPP writer の書込停止とタスク数の直接計測**: ライタ書込停止の直接試験、トキオタスク数の直接計測。
- **connect timeout 実試験と BLOCKED 早期 return の区別**: 実 timeout 成立と BLOCKED 早期 return を区別して記録。
- **回収未確認（unconfirmed reaping）の決定的 fault**: unabortable タスクは current-thread runtime で deadlock するため構造実装＋ログで担保、決定的試験は PENDING。
- **SessionGate 失効後の通常データ配送停止の完全版**。
- **ICMP 外部 Identifier の実 Ping Socket 疎通**（環境 BLOCKED）。

（第2/3セッションのレビュー項目・第6〜12回レビューの解決分は §3・§4 と `docs/TEST_MATRIX.md` を参照。解決済み項目: Manager 子回収伝播・Supervisor abort 後 join・親子停止期限・SessionGate データパス境界・Writer 別キュー・ICMP Identifier 照合・TTL/MTU/DF エラー・smoke fuzz・TLS 世代・CLI/設定検証・init ファイル保護/入力安全。）

## 10. 環境起因で恒常的に BLOCKED な項目

- Windows 標準 SSTP クライアント相互運用（Windows 実機なし）。
- コンテナ試験: ローカルは **BLOCKED**（docker/podman ランタイムなし）。CI で `FROM scratch`・非root・全Capability剥奪・読取専用・**実TLSハンドシェイク**まで **PASS**（run `47529747740`）。
- Ping Socket 実疎通（新環境の `ping_group_range` を再確認。空なら BLOCKED）。
- 外部実通信試験は非ループバック IPv4 が必要（新環境の IP を `SSTP_TEST_EGRESS_IP` に設定）。無い環境では BLOCKED 記録し、本番 ACL を緩めない。
- 本来の coverage-guided fuzzing（cargo-fuzz/nightly 不可）。
- 実 Kubernetes クラスタ試験。

---

**次工程は Phase 7a-3c（CI 構築・資源直接計測・長時間運転・TLS運用品質残修正・OCI 化）。Phase 5/6 は環境 BLOCKED。v0.1 未完了。**

## 11. 現環境・CI 再開前の引き継ぎ（2026-12-06）

- **環境**: 新VPS（Ubuntu 24.04 / 2コア / ~1GiB RAM / 2GiB swap）。低メモリのため全回帰・最終 musl 静的ビルドは CI へ移管。
- **CI**: `ci.yml`（短時間全回帰）/ `audit.yml`（audit・deny・SBOM）/ `phase5-probe.yml`（独立クライアント結合）/ `soak.yml`（24h、Self-hosted `sstp-soak`、4×360分ステップ）。`runs-on` は `vars.CI_RUNNER` で GitHub-hosted / Self-hosted 切替。`docs/CI.md` に構築手順。
- **直近の緑 CI**: run `47529747740`（7/7 PASS）、Phase5 run `47581767175`（PASS）。**最終変更後の全回帰は未実施**（GitHub Actions 課金/支出上限エラー）。
- **Phase 5**: 独立 sstpc+pppd で TLS/CHAP/CB/IPCP・内部ping・外部UDP/TCP・2端末間通信・非特権 scratch コンテナ実通信 PASS。実DNSは制御下DNSで構成（未実行）。Windows実機・Ping Socket実疎通は BLOCKED。
- **ベースライン計測**: IDLE RSS≈5.97MiB / FD=10 / threads=3、内部TCP≈24.2 MB/s、切断後復帰。
- **修正した製品バグ**: PPP Address/Control プレフィックス、CHAP Success 末尾スペース、Router IPv4 判定、rustls-pemfile→PemObject。
- **次**: CI 再開（課金復旧 or Self-hosted）後、同一コミットで全回帰・audit・phase5 を実行し PASS/FAIL を記録。その後、24h Soak、TLSホットリロード長時間、OCI 配布、Windows/Ping 手順の README 整備。新機能追加は行わない。