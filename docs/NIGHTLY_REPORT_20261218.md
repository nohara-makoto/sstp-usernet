# 夜間作業報告 2026-12-18（U-NET / U3 Candidate4 / U-CLIENT C0）

- 作成: `feature/unified-usernet`（`/tmp/opencode/unified`）、HEAD `2b0ed7d` の
  続きとして docs-only で追加。製品コード/CI/稼働環境/旧Soak/Maildir/他
  プロジェクトは変更していない。
- 対象: P0 実行環境/安全管理、P1 U3 Candidate4 同一4-tuple、P2
  shutdown/teardown、P3 資源回収/品質、P4 Candidate4 総合判定、P5/P6
  U-CLIENT C0 成立性/計画、P7 U-NET既存製品静的レビュー、P8 Git文書ドリブン、
  P9 自律継続、P10 最終報告。
- 区分の定義: PASS=実施/確認済み、FAIL=不合格または意図的な赤（記録保持、
  安易に消さない）、BLOCKED=設備/権限/正式承認/未分離で完了不能、
  NOT RUN=未実行。部分BLOCKEDは理由と解除条件を明記。
- 正式なmaster統合、タグ、Release、本番配備、依存の恒久fork、新規24h Soak、
  U3正式製品採用、U-CLIENT製品実装は**別承認**。本報告はそれらを承認しない。
- 旧24h Soak は INTERRUPTED のまま保全。再開/新規Soakなし。Maildir/メール/
  システム設定/他者プロセス/他プロジェクトに介入していない。

## 1. 夜間作業総括

| 項目 | 結果 | 補足 |
|---|---|---|
| P0 環境/容量/安全 | PASS | /home 51G使用/229G空 (19%)、/ 18G/78G (19%)、/tmp 460M/3.9G (12%)、Mem 11.4GB/available 8.0GB。警告/新規ビルド停止なし。重量ビルド同時実行なし。大容量/一時は既存の /home・/tmp/opencode を使用。 |
| P1 同一4-tuple | PASS（結論）＋部分BLOCKED（exact mechanism） | TIME-WAIT中はNOT ESTABLISHED（期待）、clean CLOSED+3sでVERIFIED、failed SYN後は~12sでVERIFIED（30sも）。matrixの意図的赤はcontamination/cooldown記録。exactなserver-side leftoverは未分離。 |
| P2 shutdown/teardown | PASS（実測）＋部分BLOCKED（accept-only/yieldのFIN未送信原因） | 15s/15sで6シナリオ。FIN送信時はshutdown ~10.0-10.1s（TIME-WAIT）、accept_only/yieldはFIN 0/pending 15s。peer EOFハーネスバグ修正。 |
| P3 資源回収/品質 | PASS（測定）＋測定ギャップ | staged 56、scaling 100/500/1000（計1660）green。FD 4/OS tasks 3安定、RSS高水位、frames clear、parse 0。internal netstack sockets/Tokio tasksはNOT_EXPOSED。 |
| P4 総合判定 | CONDITIONAL GO（研究）/製品は条件付き | 詳細§5。実WSTP/TUN/ABC/製品統合はNOT RUN/未主張。 |
| P5/P6 U-CLIENT C0 | PASS（文書/計画のみ） | `ae910ee`。CONDITIONAL GO（C0/C1 PoC）、実装/顧客/機器/マージ/Releaseは対象外。 |
| P7 U-NET静的レビュー | PASS（文書/指摘） | `2b0ed7d`。重大静的欠陥なし、テスト誤PASS/グローバル上限/ライセンス/SBOM/DNS-U2ステータス等の指摘。製品コード変更なし。 |
| P8 Git文書ドリブン | PASS | ブランチ/コミット分離、staged diff/容量確認、force push/削除なし、秘密/バイナリ/target未commit。 |
| P9 自律継続 | PASS | P1で停止せず、U3測定→U4評価→U-CLIENT C0→P7→P10へ継続。 |
| P10 最終報告 | 本文書 | 15項目。正式採用/Release/Soak/U3製品採用/U-CLIENT実装は別承認。 |

テスト/品質（研究crate）: `--skip reconnect_matrix_verified` のserialは
lib 7 + lifecycle 15 + passive 3 green、548.31s（scaling 339.46sと
timing 71.59sを含む）。matrix単体は15/16 green＋1意図的赤、19.01s。
parallel（matrix/scaling除外）はlib 7 + lifecycle 14 + passive 3 green、
86.80s。fmt/clippy `-D warnings` clean。scaling 100/500/1000は
339.46sでgreen、timing matrixは71.59sでgreen。

## 2. Candidate4 再接続問題の調査（P1）

### 2.1 対象と前提

- 研究ブランチ `research/u3-candidate4`、base `aa55130`/`60a9fa7`/`e1b2b4d`。
  netstack-smoltcp 0.2.5 / smoltcp 0.14、直接raw IP、TUN/特権なし、実WSTP/
  TUN/ABCなし。0.2.5維持、上流無改変、unsafe追加なし、fork/更新なし。
- 前回結果: `same_timewait` NOT ESTABLISHED、`new_port_timewait` VERIFIED、
  `same_after_closed` NOT ESTABLISHED、`new_after_closed` VERIFIED。意図的な
  赤を安易に消さず、追加調査した。

### 2.2 10観点の実証/推測の分離

1. **peer側/server側の終了状態**: peerはTIME-WAIT 6ms、CLOSED 10006ms
   （smoltcp CLOSE_DELAY 10s）。server側のsmoltcpソケット状態は公開APIで
   非公開。server側はrunnerが`Closed`のみ除去（netstack tcp.rs:220-236,
   338-341）で、TIME-WAIT/非Closedは残り得る。server側の実状態は推測を含む。
2. **peer CLOSED時点のserver側**: peer CLOSED後もserver側の非Closed/古い
   4-tupleが残る可能性。clean probe（prior failed SYNなし）では
   CLOSED+3sでsame 4-tuple VERIFIED。failed SYN後は3sでNOT、12sでVERIFIED。
   これはserver-side leftover/コールドダウンと整合するが、exact stateは未確認。
3. **旧/新ソケットのライフサイクル**: attempt socketは記録後にSocketSetから
   除去。旧client socketはCLOSED後に除去。server側runnerはClosedのみ
   除去。failed SYNのserver-side半開/非Closedが残る可能性。
4. **SocketSetの登録/解除**: runnerは`HashMap<SocketHandle, SharedControl>`と
   `SocketSet`を管理し、Closedのみ両方から除去。SYN-RECEIVED/半開の自動
   除去/期限は公開APIでは確認できない（smoltcpのkeepalive 28s/timeout
   7200s設定はあるが、runnerの除去条件はClosed）。
5. **TcpListenerのaccept管理**: SYNごとに新TcpSocketを作成し`listen`、
   TcpStreamをlistenerチャネルへ。既存4-tupleとのdedup/半開の扱いは
   公開実装に明示なし。failed SYN後のsame 4-tuple SYNが既存ソケット/
   listenと競合する可能性。
6. **netstack内部の接続管理**: 上記のrunner/ソケット管理。内部ソケット数は
   非公開（NOT_EXPOSED）。サーバー側のacceptログ/フレームで代理観測。
7. **タイマー/非同期タスク**: smoltcp TIME-WAIT 10s、keepalive 28s/timeout
   7200s、poll_shutdownはsocket ClosedまでPending。harnessはblocking peer/
   spawn_blocking/専用スレッド、asyncテストからmpsc recv_timeout/joinを
   除去済み（P0-2）。3s/12s/30sの待機は測定/コールドダウンで、製品修正の
   固定sleepではない。
8. **ハーネスの測定上の問題**: ①peer EOFを空バッファコールバックで判定して
   いた（`RecvError::Finished`を見落とし）→修正。②matrixはfailed
   same-TIME-WAIT後に3sしか待たず、12s probeと不一致 →cooldown/contamination
   として記録、赤は保持。③server-side state非公開。④process-wide metrics/
   test-held framesの分離。⑤echoの明示shutdown+200ms lingerはharness
   対策（ライブラリ結論ではない）。
9. **上流仕様/TIME-WAIT以外の要因**: TCPのTIME-WAIT/2×MSL、即時同一4-tuple
   再利用は標準で保証外。TIME-WAIT以外はfailed SYNのserver-side leftover/
   コールドダウン、3s vs 12s、30sもVERIFIED。exactな要因（SYN-RECEIVED/
   TIME-WAIT/listen残留）は未分離。
10. **要件の分類案（変更なし）**: 必須は「新規ソースポートでの再接続」、
    「clean CLOSED後の同一4-tuple再利用（十分なcooldown後）」、認証/Crypto
    Binding/データ/終了。望ましい/任意は「TIME-WAIT中の即時同一4-tuple
    再利用」「shutdown Futureの10s未満完了」。必須とされた場合のみ
    BLOCKED/上流対応。製品要件は緩和していない。

### 2.3 追加試験と結果

- `same_tuple_release_probe`（clean、prior failed SYNなし）: old CLOSED
  ~10007ms → same 4-tuple +3s VERIFIED（accept seq 1、データecho、
  TIME-WAIT）、16.01s。
- `same_tuple_after_failed_syn_wait`: TIME-WAIT中same 4-tuple 2s試行は
  NOT ESTABLISHED（期待）→ old CLOSED待ち → 12s待ち → same 4-tuple
  VERIFIED（accept seq 3、データecho、TIME-WAIT）、new-port control
  VERIFIED、28.02s。30s待ちもVERIFIED（先行測定）。
- `reconnect_matrix_verified`: same_timewait NOT（SYN-SENT/3s/no accept）、
  new_port_timewait VERIFIED（seq 3/9→9）、same_after_closed NOT
  （failed SYN後3s、SYN-SENT/3s/no accept）、new_after_closed VERIFIED
  （seq 7/13→13）。`after_same.verified()`必須のため意図的赤（19.01s）。
  コメントに12s probe/clean probeとの関係を記録。赤はcontamination/
  cooldownの記録で、製品要件の緩和ではない。
- 結論: TIME-WAIT中の即時同一4-tupleはNOT ESTABLISHED（標準/保証外）。
  clean CLOSED+3sでVERIFIED、failed SYN後は~12sでVERIFIED。exactな
  server-side leftoverは未分離 → **部分BLOCKED/継続調査**（解除条件:
  server-side socket/4-tupleの観測または専用probeで要因を確定）。
  実用上のcooldown/new-port方針は成立。要件変更なし。

## 3. shutdown / teardown 実測（P2）

- 15s shutdown limit / 15s peer observe、peer EOFを`RecvError::Finished`で
  検出する修正後。6シナリオ独立harness、71.59s。
- 結果:

| scenario | write | FIN | shutdown | peer EOF | data | states |
|---|---|---|---|---|---|---|
| accept_only | 0 | 0 | pending 15s | false | 0 | ESTABLISHED |
| accept_yield | 0 | 0 | pending 15s | false | 0 | ESTABLISHED |
| accept_short_wait 50ms | 0 | 1 | ~10003ms | true | 0 | CLOSE-WAIT→LAST-ACK→CLOSED |
| read_wait 200ms | 0 | 1 | ~10003ms | true | 0 | 同上 |
| small_data 256B | 256 | 1 | ~10006ms | true | 256 | 同上 |
| large_data 256KiB | 262144 | 1 | ~10088ms | true | 262144 | 同上 |

- サマリ: no_write FIN 2/4（short/read）、data FIN 2/2（small/large）、
  shutdown done 2/4 + 2/2。FIN送信とshutdown Future完了は別。FIN送信時は
  ~10.0-10.1s（smoltcp TIME-WAIT/CLOSE_DELAY）でFuture完了。accept_only/
  yieldはFIN 0/pendingで、wait/read/dataでFINが変わる。待機追加は測定のみ、
  製品修正にしていない。旧peer EOF未検出はハーネスバグで修正。
- 解釈: 0.2.5の`poll_shutdown`はsocket ClosedまでPendingで、active closerの
  TIME-WAIT 10sを含む。FIN自体はwait/dataでprompt。accept_only/yieldの
  FIN未送信はタスク/ランタイムのyield/スケジューリング/ランナー処理の
  可能性があり、exact causeは未分離 → **部分BLOCKED/継続**（解除条件:
  最小再現/task instrumentationでライブラリ/ハーネスを切り分け、必要なら
  上流reduction）。製品として固定sleepを追加しない。
- Drop-only gap（0.2.5のaccepted-stream DropでFINが不確実）はharnessの
  明示shutdown+lingerで回避。製品/ライブラリの修正ではない。

## 4. 資源回収と性能（P3）

### 4.1 staged/既存基準

- 5 stage（normal/drop/timeout/cancel/reconnect）×10 + follow-up、56 accepted。
  FD 4（base/peak 4）、OS tasks 3（base 2）、RSS 5504→9852KB（clear後も
  同じ; アロケータ高水位でリーク証明にしない）、frames 90前後→clear 0、
  parse 0。内部netstackソケットは非公開でNOT_EXPOSED。43接続の既存試験は
  基準として保持。

### 4.2 scaling 100/500/1000（serial、339.46s）

各batch後に20回のreconnect mini-phase、frames clear前後、post-drop記録。

| batch | added（+reconnect） | cumulative | elapsed | accepted | frames | parse | FD | RSS kB | OS tasks |
|---|---|---|---|---|---|---|---|---|---|
| 100 | 120 | 120 | 24.52s | 120 | 1078→0 | 0 | 4 | 8412（base 5692） | 3（base 2） |
| 500 | 520 | 640 | 106.27s | 640 | 4680→0 | 0 | 4 | 8616 | 3 |
| 1000 | 1020 | 1660 | 208.46s | 1660 | 9180→0 | 0 | 4 | 9192 | 3 |
| final/post-drop | +1 | 1661 | — | 1661 | — | 0 | 4 | 8832 | 3 |

- FD/OS tasks安定、RSS高水位 5692→9192→clear/post-drop 8832（テスト/アロ
  ケータ/ランタイム高水位、ライブラリ単独のリーク証明にしない）。framesは
  test-heldでclear前後を分離。internal netstack sockets/Tokio tasksは
  NOT_EXPOSED。1000 batchは1020接続で208.46s（~0.2s/conn、harness込み）。
- スループット/遅延/24h Soakは未測定。debug/単一マシン。RSSはprocess-wide
  （test+library+runtime）で、library-onlyのリーク証明ではない。
- 品質: serial（matrix除外）25 passed/548.31s、parallel（matrix/scaling
  除外）24 passed/86.80s、matrix単体15/16+1意図的赤/19.01s、fmt/clippy
  clean。scaling 339.46s green、timing 71.59s green。

## 5. Candidate4 総合採用判定（P4）

- 評価doc: `docs/U3_CANDIDATE4_ASSESSMENT_20261218.md`（research cd990e6）。
- 成立済み: passive TCP accept、TCP echo/data、ESTABLISHED/データ/FINの
  検証、新ポート再接続（TIME-WAIT/CLOSED後）、clean same 4-tuple
  CLOSED+3s、failed SYN後~12s、staged/scaling資源回収（FD/OS tasks安定、
  frames clear、parse 0）、peer EOF/isActiveのハーネス修正、fmt/clippy。
- 未成立/制約: TIME-WAIT中の即時same 4-tuple（期待/保証外）、failed SYN後
  3sではNOT（~12sでVERIFIED）、poll_shutdownの10s TIME-WAIT完了、
  accept_only/yieldのFIN未送信（cause未分離）、Drop-only gap、内部ソケット/
  Tokio tasks非公開、real WSTP/TUN/ABC/製品統合/ベンダー互換はNOT RUN。
- 判定: **CONDITIONAL GO（研究プロトタイプ）**。製品採用は条件付きで、
  ownerレビュー、mandatory/desirableの分類、上流issue/reductionまたは
  cooldown/10s TIME-WAITの受容、統合/セキュリティ/資源/ビルド試験が条件。
  必須が「TIME-WAIT中の即時same 4-tuple」または「10s未満のshutdown完了」
  なら**BLOCKED**（上流/検証済み代替がない限り）。fork/unsafeなしで成立する
  範囲はpassive accept/TCP/新ポート再接続/cooldown付き資源回収。候補3は
  既存WSTP L4への受動ブリッジでcrate拡張/無改変原則の確認が必要、候補2は
  TUN/特権でユーザーモード方針に逆行。候補4を研究候補として維持。
- 実WSTP/TUN/ABC/製品統合はNOT RUN/未主張。master/タグ/Release/本番/
  新規Soak/U3正式採用は別承認。

## 6. U-NET既存製品レビュー（P7）

- レビューdoc: `docs/UNIFIED_USERNET_STATIC_REVIEW_20261218.md`（product
  2b0ed7d）。読み取り専用/静的。製品コード/CI/稼働環境の変更なし。動的
  試験/ビルド/cargo-deny/cyclonedx/Windows-musl再ビルド/実クラスタ/K8s/
  SNI/Windows実機はNOT RUN（既存CI記録は参照で再実行ではない）。
- 結論: 重点項目に重大な静的欠陥なし。主な指摘:
  1. `tests/session_teardown.rs`のFD/RSSヘルパーが/proc失敗で0を返し、
     リソース漏れ試験が誤PASSし得る（Result化/fail-closed提案）。
  2. ICMP未完了のグローバル/集約上限の明示assertが未確認（max_clients×1024
     は有限だが最大~67M、グローバル上限/試験の提案）。
  3. `r-efi` 5.3.0/6.0.0がMIT OR Apache-2.0 OR LGPL-2.1-or-laterの
     デュアル。MIT/Apache選択でLGPL回避可能だが、SBOM/deny/選択記録が
     未整備、cargo-deny/cyclonedx NOT RUN。法務/配布は別承認。
  4. DNSはIPCP広告＋通常UDP/TCP実宛先relay/ACLだが、DNS解決のインター
     セプト/分割DNS/統合認可（R-06）は未実装。U2/root/UDP/分割DNSの
     未実装ラベルが必要。
  5. U2はinterface/unit（InternalResolver 3/3、None従来）。root実配線は
     内部TCP/VXLAN後、UDP内部/VXLANはU4依存で未実装（fail closed）、
     WSTP端末IPはU3依存。Windows標準SSTP実クライアント/K8s/SNI/T27-T31は
     未完了/NOT RUN。U1/P3は統合済み、U3/U4は研究/隔離PoC。
  6. その他: 製品src/testsに`is_active`未検出、TUN/client/raw依存なし、
     srcにcfg(target_os)なし（WSTPは小さなcfgシーム）、default wstp/
     test-only feature、`insecure-debug-pap`のrelease/CI guard提案、
     ignoredはlong/manual/benchのみ、FD/RSS以外のlet _/unwrap_orは
     cleanup/ignored manual測定。ACL deny優先/allow_public/Gateway/IPAM
     世代/RAII/回収は静的に整合、追加e2e/文書化を提案。
- 修正提案はレビューdocの優先表（高: テストヘルパー/U2ステータス、
  中: ライセンス/SBOM/グローバル上限/DNS、低: ACL/Gateway/IPAM/CI/テスト
  規律）。製品コード変更なし。U2を「完了」と表現せず、U3/U4不成立時も
  U2の外部/既存動作を維持し内部不成立はfail closed/非フォールバック。
  正式採用/マージ/Release/Soak/本番は別承認。

## 7. U-CLIENT 成立性判定（P5/P6）

- ブランチ `feature/unified-client`、worktree `/home/makoto/sstp-client`、
  base `821a95d`、C0文書コミット `ae910ee`（`docs/U_CLIENT_FEASIBILITY.md`
  442行、`docs/U_CLIENT_DEV_PLAN.md` 279行）。docs-only、実装/顧客/機器/
  マージ/タグ/Release/配備なし。
- 判定: **CONDITIONAL GO（C0/C1 PoC）**、BLOCKEDではない。既存WSTPクライアント/
  ループバックSOCKS5/HTTP CONNECT/UDP ASSOCIATE/エンジンはWSTP側で再利用
  可能。標準SSTP/PPPクライアント、Crypto Bindingクライアント、共有1セッション
  +内部フロー多重化（サーバーの1ユーザー1セッション制約）、プロファイル/
  資格情報/DNS/状態分離、重複網/ホスト鍵衝突、normal VPN/TUN、Windows/Linux
  ビルド/CI、credential/共有端末の分離は未実装/要設計。
- P6 16項目はfeasibility §15に対応: サーバー再利用範囲/クライアント未実装/
  仕様適合/依存保守/U3再利用/受動accept vs 能動connect/TCP-UDP-DNS/
  Windows標準ユーザー/musl static/プロセス分離/資格情報分離/通常Proxy共存/
  Tera Term-WinSCP/資源概算/試験環境/OSSライセンス。vendor（RRAS/SoftEther/
  MikroTik）は候補/未検証で、成功を製品互換としない。実WSTP/TUN/ABC/
  製品統合はNOT RUN。
- 主要リスク: SSTP/PPP/Crypto Binding相互運用、1セッション多重化、重複網/
  SSH host-key/known_hosts衝突、共有端末/同一UIDのloopbackアクセス、
  資格情報、vendor MFA/失効、0.2.5のライフサイクル、normal/proxy共存、
  資源/build/static/license。Tera Term/WinSCPはproxy対応だが、同一
  IP:portを別プロファイルで使う場合のhost-key衝突は要試験（検証無効化は
  禁止）。resourceはサーバープロトタイプのFD/tasks安定/RSS高水位を参考に
  するが、クライアントの実数は測定必要（internal/Tokio tasksは非公開の
  可能性）。
- 推奨: C1単一プロファイル/自己サーバ/共有1セッション/TCP SOCKS5 CONNECT+
  HTTP CONNECT/no OS変更→ C2第三者/UDP-DNS→ C3複数/重複/分離（per-profile
  process+supervisor推奨）→ C4 WSTP共通化/normal VPN共存（Linux TUN任意、
  Windows TUN今回なし）→ C5実アプリ/権限/耐久/配布。C1はownerレビュー後、
  ラボ/信頼証明書/テストアカウント/共有セッション設計/資源/セキュリティ
  レビューが条件。実装は別承認。

## 8. U-CLIENT 推奨開発順序と工数（P5 §8.4）

| Phase | 内容 | 概算（1 Rustエンジニア、幅/前提） | ゲート |
|---|---|---|---|
| C0 | 成立性/計画（完了） | 完了 | ownerレビュー |
| C1 | 標準SSTP単一プロファイル/TCP PoC（共有1セッション、SOCKS5/HTTP CONNECT、no OS変更） | 4-8週（3-10） | C1 acceptance（auth/Crypto Binding/データ/拒否/no OS change/teardown/build） |
| C2 | 第三者SSTP interop＋UDP/DNS | 3-6週（2-8） | CT02/CT04 subset、拒否/非フォールバック |
| C3 | 複数/重複網/分離（per-profile process推奨） | 6-12週（4-16） | CT03/CT05/CT07/CT08、isolation/load |
| C4 | WSTP共通化/normal VPN共存（Linux TUN任意、Windows TUNなし） | 8-16週（6-24） | CT01/CT08、回帰/復元/排他 |
| C5 | 実アプリ/権限/耐久/配布準備（正式Releaseは別） | 6-12週（4-16） | CT06/CT07/CT08、support/SBOM |

- 逐次合計 概算27-52 engineer-weeks＋レビュー/セキュリティ。並行/再利用で
   wall-clockは短縮可能だが、ゲート/レビューは短縮しない。前提: 1名の
  経験Rustエンジニア/パートタイムのレビュー/ラボ環境/既存WSTP・サーバー
  プリミティブのreuse/upstream-first。C1がcritical path。
- 最初の実装単位: client-only `sstp-client`（feature/crate）でSSTP/PPP
  セッション+MS-CHAPv2+IPCP+Crypto Binding+TCP relay harness→SOCKS5 CONNECT/
  HTTP CONNECT→limits/teardown/recovery→UDP/DNS→second server→multi-profile/
  duplicate→WSTP/normal VPN→real apps。サーバー変更なし、TUN/client依存を
  サーバーに混入しない。1セッション/プロファイルを維持し、複数セッションで
  1ユーザー1セッション制約を回避しない。
- CT01-08対応/装備/中止条件/owner判断は開発計画docに記載。重複網2社同時
  接続と通常VPN維持は必須のまま。C1以降はレビュー後。

## 9. 他社SSTP互換性調査（P5/P6）

- 候補: self sstp-usernet（IPv4/MS-CHAPv2/IPCP/DNS/1セッション/ACL/egress/
  テストCA/失効の注意）、Windows Server RRAS、SoftEther VPN Server、
  MikroTik RouterOS。**すべて候補/未検証**（C0はvendorサーバー/版/機能を
  実行していない）。公式ドキュメント/版/設定/パケットをC1/C2で記録し、
  成功を製品全体の互換と表記しない。
- 仕様: MS-SSTP（TLS/SSTH/PPP/Crypto Binding）、RFC 1661/1332/1877（PPP/
  IPCP/DNS）、RFC 2759/3079（MS-CHAPv2/MPPE鍵導出）、RFC 1928（SOCKS5
  CONNECT/UDP ASSOCIATE）、HTTP CONNECT（RFC 9110/7231系）、Windows VPN
  API/Add-VpnConnection。RFC 1928/2759/3079は2026-12-18にRFC Editorから
  取得。vendor固有のSSTP/MPPE/MFA/失効/端末ポリシーは未確認。
- 確認項目: 標準SSTP、TLS/証明書/失効、PPP認証（MS-CHAPv2のみ/他方式の
  拒否）、IPCP/DNS、Crypto Binding、1セッション/多重化、MFA/端末ポリシー、
  IPv4のみ/フラグメント/MTU、クライアントの能動connect/再接続。MPPEデータ
  暗号化/EAP/PAP/CHAP-MD5/MS-CHAPv1/IPv6は前提にしない。失敗時はfail closed/
  拒否で、検証無効化/未検証フォールバックをしない。
- 試験: CT02（self+各vendor、auth/IPCP/能動TCP/teardown/不正cert/認証/
  Binding拒否）、CT03（2社同時/重複網/SOCKS5/CONNECT）、CT04（DNS）、
  CT06（Tera Term/WinSCP）、CT07（権限/OS差分）。実機/隔離実通信/模擬/
  未実施を分け、証跡（版/コミット/OS/設定/再現）を残す。

## 10. 発見した不具合/懸念

1. 研究harnessのpeer EOF未検出（空バッファコールバック）→`RecvError::
   Finished`で修正。これはharnessの測定バグで製品/ライブラリの欠陥ではない。
2. `reconnect_matrix_verified`のsame_after_closed NOT ESTABLISHEDは、failed
   same-TIME-WAIT後の3s待ち/contamination。12s/clean probeでVERIFIED。
   意図的赤として保持（安易に消さない）。exactなserver-side leftoverは未分離。
3. netstack-smoltcp 0.2.5: `poll_shutdown`がsocket Closed（TIME-WAIT含む）
   までPending、runnerはClosedのみ除去、Drop-only FIN gap、内部ソケット/
   Tokio tasks非公開。FINはwait/dataでprompt、accept_only/yieldはFIN 0/
   pending 15s（cause未分離）。上流issue/reduction/観測の候補。製品要件が
   即時再利用/10s未満shutdownならBLOCKED条件。
4. 製品テストのFD/RSSヘルパー（/proc失敗で0）による誤PASS条件。グローバル
   ICMP上限の明示assert未確認。`r-efi`デュアルLGPL/SBOM/deny/cyclonedx
   NOT RUN。DNS統合認可/U2のroot/UDP/WSTP IPの未実装ラベル。製品コード
   変更なし（テスト/文書/CI/ライセンス手続きの提案）。
5. U-CLIENT: 実装なし（C0文書のみ）。SSTP/PPPクライアント/共有1セッション
   多重化/プロファイル分離/重複網/ホスト鍵/共有端末/資格情報/vendor互換/
   ビルド/資源は未検証。Tera Term/WinSCPの同一IP:port host-key衝突、
   共有端末のloopbackアクセス、normal/proxy自動切替の禁止が要設計。
   製品/顧客/機器/マージ/Releaseは対象外。

## 11. BLOCKEDと解除条件

- P1 exact server-side leftover: **部分BLOCKED/継続**。解除: server-side
  socket/4-tuple状態の観測（公開API/計測）またはfailed SYN後のdedicated
  probeで要因確定。実用方針（new port/clean CLOSED 3s/failed SYN ~12s）は
  成立。要件変更なし。
- P2 accept_only/yieldのFIN未送信原因: **部分BLOCKED/継続**。解除: 最小
  再現/task yield/ランナー処理のinstrumentationでライブラリ/ハーネスを
  切り分け、必要なら上流reduction。FIN/10s TIME-WAITの実測は成立。
  固定sleepの製品導入はしない。
- P3 internal netstack sockets/Tokio tasks: **測定ギャップ**（NOT_EXPOSED）。
  解除: 上流の観測API/計測（上流無改変の範囲）またはharnessの明示的
  代理/限界記録。FD/OS tasks/RSS/framesの結論は有効。RSSはリーク証明に
  しない。
- P7 cargo-deny/cyclonedx/hashed SBOM/Windows-musl再ビルド/実クラスタ/
  K8s/SNI/Windows実機/法務: **NOT RUN/別承認**。解除: ツール/環境/承認。
- U-CLIENT vendor/Windows/Linux実機/資源/ホスト鍵/共有端末: **NOT RUN**。
  解除: ラボ/実機/試験。C1はownerレビュー/ラボ/条件が前提。
- 正式master/タグ/Release/本番/新規24h Soak/U3正式製品採用/U-CLIENT製品
  実装/依存恒久fork: **別承認**（本報告ではNOT RUN/未承認）。旧Soakは
  INTERRUPTEDのまま。

## 12. 責任者判断事項

1. 同一4-tupleのTIME-WAIT中即時再利用とshutdownの10s未満完了を
   **mandatory**にするか、**desirable/任意**（new port/clean CLOSED 3s/
   failed SYN ~12s cooldownを必須）とするか。推奨: 後者。
2. netstack-smoltcp 0.2.5のまま上流issue/reductionを狙うか、cooldown/10s
   TIME-WAITを文書/運用で受容するか。代替unmodifiedスタックの評価要否。
3. U-CLIENT: C1はproxy-only/TCPから開始か、normal VPN/TUNを前倒しか。
   プロファイルはper-process process+supervisorか単一プロセスか。共有端末/
   ローカル認証/同一UID分離の要求。vendorサポート行列/版、UDP/QUIC、
   Windows TUNの将来、資源/負荷目標、ライセンス/SBOM/配布/コード署名。
4. P7: FD/RSSヘルパー修正、グローバル資源上限の実装/設定、DNS-aware policy
   の要否、U2/root/UDP/WSTP IPの完了条件/順序、cargo-deny/cyclonedx/
   SBOM選択、法務/配布。製品コード変更は別承認。
5. 正式採用/master/タグ/Release/本番/新規Soak/U3製品採用/U-CLIENT実装/
   依存forkの別承認。旧Soak/Maildir/他プロジェクトの保全。

## 13. Gitブランチ/コミット一覧

- `research/u3-candidate4`: `aa55130` → `60a9fa7` → `e1b2b4d` →
  `cd990e6`（第三次測定/peer EOF/ESTABLISHED化/probes/scaling/評価doc）。
  作業ツリーclean。0.2.5維持、上流無改変、fork/unsafeなし。
- `feature/unified-usernet`: `bc485b0` → `bd80f06`（第2次ハーネス記録）→
  `2b0ed7d`（静的レビュー）→ 本報告（docs-only）。製品コード変更なし。
- `feature/unified-client`: `821a95d` → `ae910ee`（C0 feasibility/dev plan、
  docs-only）。worktree `/home/makoto/sstp-client`。
- master `27817e0` は変更なし。untracked `deploy/stage/`、`.deb` は保護し
  commitに含めない。force push/ブランチ削除なし。target/バイナリ/秘密鍵/
  認証情報/巨大ログはcommitしていない。
- worktrees: `/tmp/opencode/research-u3u4`（research）、
  `/tmp/opencode/unified`（product）、`/home/makoto/sstp-client`
  （U-CLIENT）。main `/home/makoto/project/sstp-usernet`は未変更。
- 各commit前にstaged diff/容量を確認。P8のGit文書ドリブンに準拠。

## 14. ディスク使用量/容量管理

- 実施時: /home 51G使用/229G空 (19%)、/ 18G/78G (19%)、/tmp 460M/3.9G
  (12%)、Mem 11.4GB/available 8.0GB。/home 30G未満/ / 10G未満/ /tmp 85%
  以上の停止条件には該当せず、警告条件（50G/15G/70%）にも該当せず。
- 重量ビルドの同時実行なし。scalingは既存targetのincremental test実行
  （新規の大規模release build/大容量一時生成はなし）。旧Soak/凍結worktree/
  本番バイナリ/Cargo.lockは変更なし。Maildir/メール/システム/他プロジェクト/
  他者プロセスに介入なし。
- 最終dfは報告時点の値。継続時は各工程で容量/メモリを記録し、停止条件を
  厳守。

## 15. 次回再開手順

1. 本報告/U-CLIENT C0文書/静的レビュー/評価docのownerレビュー。
2. P1/P2の部分BLOCKED: server-side leftover/accept-only FIN原因の最小再現/
   観測、必要なら上流issue/reduction。P3のNOT_EXPOSEDの観測/限界記録。
3. P7の修正提案: FD/RSSヘルパーfail-closed、グローバル資源上限/試験、
   r-efi選択/NOTICE/cargo-deny/cyclonedx/hashed SBOM、DNS/U2ステータス
   文書/試験。製品コード変更は別承認。
4. U-CLIENT: ownerレビュー後、C1ラボ（自己SSTP/信頼証明書/テストアカウント/
   共有1セッション設計/資源/セキュリティ）→ client-only session/Crypto
   Binding/TCP relay→SOCKS5/HTTP CONNECT→no OS change/teardown/rebuild/
   CI。C2以降の三者/UDP-DNS/複数/重複/WSTP/normal VPNはゲート後。
5. U2/U3/U4: unit/e2e/NOT RUNのラベル、root/UDP/WSTP IPの順序、U3/U4
   研究/隔離PoCの継続、製品正式採用/マージ/Release/Soakは別承認。
6. 正式採用/master/タグ/Release/本番/新規24h Soak/U3製品採用/U-CLIENT
   実装/依存forkは別承認。旧SoakはINTERRUPTEDのまま、再開/新規Soakは
   しない。試験/ビルドのたびに容量/メモリ/証跡/未検証/残存リスクを更新。

（以上）