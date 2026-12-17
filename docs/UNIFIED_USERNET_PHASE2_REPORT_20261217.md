# U-NET 第2次開発 Phase 2 最終報告（2026-12-17）

- 対象: U1レビュー修正、U2残作業、共通IPAM追加回帰、U3 Linux TUN隔離PoC、U4試験準備、U5品質/依存監査/文書、容量/自律/終了条件。
- 承認範囲: 第2次開発（U1修正、U2残の設計/実装/統合試験、IPAM回帰、U3隔離PoC/API評価、U4準備、U5/文書）。研究ブランチ試作は承認済み。**製品プロトコルの正式採用はPoCレビュー後**。master/タグ/Release/本番/新規24h Soak/U3-U4正式採用は別承認。
- 基準/diff: 開始時 製品 `90cc8e2`/code `99c9606`/研究 `3128b99`。R1 `b22583d`、R2-R5 `d475488`、CI deny `59ae790`/`b04810f`/`ff2af4c`、IPAM回帰 `108142e`/`e65c5d6`、Windows hardening `ff2af4c`、docs `705bbbd`/`a6637ea`、研究 U3 PoC `e9e28a8`/`a91efd1`。
- 非主張: 本報告のPASSは明示した範囲（モック/隔離/ローカル/Linux CI等）に限る。Windows実機/ABC実測/U3受動/U4対向は未取得（BLOCKED/NOT RUN）。モック/既存応答/selftestを実機PASSに数えない。旧SoakはINTERRUPTED（再開/新規24hなし）。秘密（PW/NTハッシュ/鍵/ペイロード）は記載しない。

## 12項目

1. **R1（WSTP ACL積集合/per-user制限）** — 完了。`build_wstp_base_policy`/server per-user を common∩WSTP（空=制限なし、deny union/優先、allow_public AND）へ、per-user非空は base への制限（拡張なし）。root policy 5/5、relay 12/12、gateway_relay 7/7（TCP/UDP積集合統合）、root lib 203/0/2、clippy clean。`b22583d`。互換: per-user非空は狭くなる（追加はbaseへ明示）。
2. **R2〜R6（InternalResolver インターフェース）** — R2-R5完了、R6 BLOCKED。`ResolverContext`（principal/session/authz_generation/deadline/cancel）、object-safe `RelayStream`/`BoxedStream`（OS TcpStream非依存）、`InternalResolver::resolve(ctx)`、`connect_egress_with_internal` fail-closed（pre-cancel/期限=即失敗、Err=外部フォールバックなし、Ok(Some)=汎用ストリーム）。server が TCP 接続前に principal/sid/generation/deadline/cancel を渡し term で connect前/中/relayをcancel。wstp relay 12/12（generic duplex/context/None/Err/cancel-deadline）、gateway 7/7、root 203/0/2、check/clippy clean。`d475488`。**R6（UDP内部抽象）はU4/VXLAN/内部UDPスタック依存で BLOCKED/NOT RUN**（外部UDP/flow/ACL/idle/上限/回帰は維持）。root実resolver配線/UDP抽象は内部スタック/U4後。
3. **U2残作業（非依存を先行、依存のみBLOCKED）** — 部分完了（回帰）。非依存の回帰をローカルで確認: socks5_relay 3/3（中断回収/拒否）、udp_relay 2/2（境界/ACL拒否/回収）、users 7/7（失効/上限/TOML）、root session_teardown 10/10（NAT停止/切断回収/旧UDP応答混入なし/FD-IPリークなし/再接続）、gateway_relay 7/7、ipam 12/12。内部TCP/VXLAN実配線・root resolver実配線・UDP内部はU3/U4依存でBLOCKED。WSTP端末IP割当はU3依存（IPAM成立とは別）。Windows標準SSTP実クライアント/K8s/SNI/T27-T31実機はNOT RUN。
4. **共通IPAM追加回帰** — 完了。`reserved_extra`が動的プールから除外（preferred拒否）かつ固定IP衝突をnew/allocateで拒否する試験を追加。ipam 12/12（既存11+新規1: 同時/重複/固定/枯渇/切断/再利用/旧世代分離/Gateway-broker/異常終了解放/上限/`deliver_if_current` stale+peer不一致）。`108142e`/`e65c5d6`/`b04810f`。IPAM成立とWSTP端末IP割当は別項目（後者U3）。
5. **U3 Linux TUN隔離PoC** — ハーネス実装/合格（mock/isolated）、受動acceptはBLOCKED。`harnesses/u3_isolated_poc.py`（`unshare -Urn`）3/3グループ: TUN UDPメカニクス（1/1400/2048、MTU3000、資源上限拒否、アイドル回収）、IPライフサイクル（別サブネット/旧世代拒否/新ポート成立/旧世代混入なし）、モックTCP/UDP（half-close/世代不一致拒否/現行サービス/フロー上限）。`docs/U3_ISOLATED_POC_20261217.md`、研究 `a91efd1`。既存 `u3_tun_smoke.py`（TUN単体3/3）維持。**受動accept（server→client新規フロー→TUNブリッジ）のClient Core API未実装のため実ABC 6方向は NOT RUN/BLOCKED**（解除条件: API確認→候補1-4の1つ決定→隔離/実対向で12セル実測）。
6. **ABCマトリクス/ハーネス** — 準備完了、実測NOT RUN。`harnesses/u3u4_matrix.py`（U3 6方向×TCP/UDP=12、U4 12方向×TCP/UDP=24、`--check-evidence`/`--selftest` 5/5）。実対向/underlay/WSTP TUN端末/戻り経路未整備のためABC 12/U4 24セル実測は NOT RUN/BLOCKED。既存応答/モック/selftestを成功に数えない。
7. **U4 VXLAN試験準備** — 準備完了、実測NOT RUN/BLOCKED。`docs/U4_VXLAN_API_20261217.md`（VXLAN核はuserspace実装/試験済み: ingress/戻り/flow/generation/ACL/MTU/purge、unit/integration/real/external）と matrix 24セル。不足は遠隔Dave/underlay/WSTP TUN端末/戻り経路/ABCD 24セル実測。VXLANコア作り直しではない。
8. **U5品質/依存監査/CI** — ほぼ完了（Windowsデータrelayのみ既存失敗）。`cargo deny check` 全ok・警告なし（`59ae790`/`b04810f`: CDLA allow/path version/未使用allow削除）、`cargo metadata --locked` OK、fmt/clippy root+wstp clean。Audit 49929170691 **success**。Linux CI 49929887757（b04810f, final HEADとコード同一: diffはdocs/.githubのみ）**success — tests(host/musl)含む全緑**。49931364220（final HEAD dispatch）はredundantでcancel（コードは49929887757で緑確認済み）。非特権scratch container実TLS success。Windows: matrix/loopbackデータ経路失敗は**既存・非導入**（hardened 49930759563で再現確定: ready=1/inner TLS 10回確立するがout空/target http.log 0/UDP timeout、negative合格）。原因はWindows実行/追加ログで確定、PASS未宣言。loopbackステップはff2af4cでproxy解除/readiness/retry/診断に強化。cargo audit exit 0（316 deps、CVE/RUSTSECなし）。正式SBOMハッシュはtooling pending（cargo-deny/cyclonedx未導入→今回cargo-deny導入でcheck green、SBOM生成は別）。
9. **容量（AGENTS §17）** — 監視。/home 24G/255G空き、/ 18G/78G、/tmp 30M/3.9G（しきい値内）。専用build area/TMPDIR使用、target増殖防止、旧Soak証跡保持。mail/Maildir保護。
10. **自律/終了条件** — 承認範囲の通常判断で停止せず、実装/試験/修正/再試験/commit-pushを反復。BLOCKEDは独立課題化（U3受動accept API、U4対向、Windowsデータrelay調査）。設備/仕様判断依存のみ残す。
11. **Soak** — 旧Soak INTERRUPTED（27096/86400s、SUMMARY `wstp_ok=172960 sstp_ok=17295 fail=1`、直近fail=0、binary/console SHA保全、自動収集paused）。再開/新規24h Soakなし。統合開発後の次回耐久で別途。
12. **総合/非主張/次工程** — 上記の範囲で完了/部分完了/BLOCKED/NOT RUNを厳密記録。master統合/タグ/Release/本番/U3-U4正式採用は別承認。WindowsデータrelayはWindows実行で原因調査（BLOCKED/未検証）。U3受動accept API確認/候補評価、U4対向/underlay整備、U5 OCI/Windows再試験、最終統合試験が次工程。

## 検証状況（サマリ）

| 項目 | ローカル | CI | 状態 |
|---|---|---|---|
| R1 policy/relay/gateway | 5/5/12/7/203 | — | 完了 |
| R2-R5 resolver/cancel | relay 12/12/gateway 7/7 | 49929887757 (b04810f) running | 完了(コード)/CI待ち |
| U2回帰（socks5/udp/users/teardown/ipam） | 3/2/7/10/12 | — | 完了 |
| IPAM reserved_extra | 12/12 | — | 完了 |
| U3隔離PoC（mock/isolated） | 3/3 | — | 完了(隔離)/実ABC BLOCKED |
| U4準備/ABC matrix | selftest 5/5 | — | 準備完了/実測 NOT RUN |
| U5 deny/audit | deny ok/audit exit0 | Audit 49929170691 success | 完了 |
| U5 Linux CI | — | 49929887757 **success**（b04810f, final HEADとコード同一・tests含む全緑）; 49931364220 cancelled(redundant) | 完了(green) |
| U5 Windows | — | hardened 49930759563 failure（既存・非導入） | 未検証/BLOCKED（調査） |
| U3受動accept/U4対向/ABC実測 | — | — | NOT RUN/BLOCKED |

## 次工程/解除条件

- U3: 受動accept/フローキー/世代のClient Core APIを既存APIで確定→候補1-4の比較評価で1つ決定→隔離→実対向でABC 12セル実測（`--check-evidence`）。
- U4: VXLAN対向/underlay/WSTP TUN端末/戻り経路の可用性確認→ABCD 24セル実測（U3依存範囲を分離）。
- U5: Windowsデータrelayの原因調査（Windows実行/追加ログ、可能ならtransport/runtime切り分け）→再試験。OCI/rootless/K8s/SNIは既存手順で別途。正式SBOM（ハッシュ/tooling）整備。
- Linux CI tests(host/musl)完了確認→final green記録。master/タグ/Release/本番/U3-U4正式採用は別承認。旧Soak再開/新規24hは禁止。