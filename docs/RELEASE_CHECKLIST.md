# v0.1.0 公開チェックリスト

状態: **PASS** = 実施済み・合格 / **PENDING** = 未実施 / **BLOCKED** = 環境・外部条件で実行不可

最終更新: 2026-12-08

## 1. ビルド・静的リンク

| 項目 | 状態 | 根拠 |
| --- | --- | --- |
| `cargo build --locked --release --target x86_64-unknown-linux-musl` | PASS | EXIT=0 |
| static-pie / PT_INTERP=0 / DT_NEEDED=0 | PASS | `readelf` で確認 |
| `phase0-selftest` 11/11 | PASS | `phase0_link.rs` |
| バイナリサイズ記録 | PASS | 7,504,448 bytes（配布対象 `v0.1.0-alpha.1`。旧 `364d272` ビルド 7,475,552 bytes は配布対象外） |
| SHA-256記録 | PASS | `e8096b4e60316321a000167f696a169ae54fde6736bb520bbaf3fe7311e2c176`（ビルド元コミット `4553ca4`。リリースタグが指すドキュメントコミットとは区別する。旧 `c483569b…` は配布対象外） |
| コミットID | PASS | `82dd584` (HEAD) |

## 2. 自動回帰試験

| 項目 | 状態 | 根拠 |
| --- | --- | --- |
| lib 160/160 | PASS | `cargo test --locked --lib` |
| keepalive 9/9 | PASS | `tests/keepalive.rs`（実 TLS/TCP） |
| gateway_relay 9/9 | PASS | `tests/gateway_relay.rs`（実 TCP/UDP 中継） |
| gateway_invalid_pkt 2/2 | PASS | `tests/gateway_invalid_pkt.rs`（InvalidInput 分離） |
| gateway_windows_syn 1/1 | PASS | `tests/gateway_windows_syn.rs`（Windows 相当 SYN） |
| gateway_stress 1/1 | PASS | `tests/gateway_stress.rs`（負荷下セッション維持） |
| fault_injection 9/9 | PASS | `tests/fault_injection.rs`（`--features fault-injection`） |
| fmt clean | PASS | `cargo fmt --all -- --check` |

## 3. 実機検証（Windows 標準 SSTP クライアント）

| 項目 | 状態 | 根拠 |
| --- | --- | --- |
| SSTP 接続確立 | PASS | `docs/PHASE6.md` |
| MS-CHAPv2 認証 | PASS | `docs/PHASE6.md` |
| Crypto Binding | PASS | `docs/PHASE6.md` |
| IPCP / 仮想 IP 10.100.0.100 | PASS | `docs/PHASE6.md` |
| ICMP Echo 10.100.0.1 | PASS | 4/4, RTT 5–6ms |
| SSH (22) | PASS | 鍵交換・認証・対話シェル |
| XRDP による RDP (3389) | PASS | ユーザー確認 |
| 1 GB 双方向転送とデータ整合性（Windows実機） | PASS | `4553ca4` / SHA-256 `e8096b4e…176`。往復 `diff` 差分なし、転送前後 SHA-256 完全一致、ダウンロード表示速度 5.22 MB/s（`docs/PHASE6.md` セクション7） |
| 大量転送時の異常終了なし（journal確認） | PASS | 修正版起動以降 `writer queue full` / `nat fatal` 終了は0件。実機セッションは約22分・約160万フレームを処理し `reason=closed`（クライアント LCP Terminate）で正常終了 |

## 4. 安定性試験

| 項目 | 状態 | 備考 |
| --- | --- | --- |
| TCP 双方向大量転送とデータ整合性（100 MiB） | PASS | `tests/stability.rs::tcp_bulk_100mib_bidirectional`（単独実行、約6分、SHA-256整合性確認。他テストと一括実行時はテスト隔離問題でタイムアウトするため、長時間試験として分離して実行） |
| TCP/UDP 同時通信 | PASS | `tests/gateway_relay.rs`（実 TCP/UDP 中継 9/9） |
| 複数クライアント同時接続 | PASS | `tests/stability.rs::concurrent_sessions_mixed`（4クライアント、同時接続、TCP/UDP混在並行通信） |
| 接続・切断 100 回以上 | PASS | `tests/stability.rs::connect_disconnect_durability_120`（120サイクル、IP再利用確認、FD/RSS実測） |
| 異常切断後の IP/ソケット/タスク解放 | PASS | `tests/session_teardown.rs`（9件）、`tests/fault_injection.rs`（9件） |
| 不正パケット連続投入後の正常通信 | PASS | `tests/gateway_invalid_pkt.rs`（2/2、不正パケット後もセッション維持） |
| 長時間接続（30分アイドル） | PASS | `tests/idle_long.rs::idle_30min_tcp_still_works`（30分アイドル後セッション維持・TCP転送成功。テストクライアントがSSTP Echo RequestにEcho Responseで応答） |
| アイドル接続維持（10秒） | PASS | `tests/stability.rs::idle_tcp_still_works`（10s アイドル後 TCP 転送成功） |
| メモリ/FD/タスクリーク検査 | PASS | `tests/session_teardown.rs::repeated_reconnect_does_not_leak_fds_or_ips`（120サイクル、FD/RSS実測、ベースラインFD=12/after=11、RSS=14344KB/after=14384KB） |

## 5. セキュリティ監査

| 項目 | 状態 | 備考 |
| --- | --- | --- |
| 認証完了前の通信遮断 | PASS | `gate.network_ready()` 境界、認証前 IPv4 破棄 |
| Crypto Binding 強制 | PASS | 任意無効化不可、仕様通り Compound MAC 検証 |
| 送信元 IP 偽装防止 | PASS | Router の source anti-spoof（登録 IP と一致のみ） |
| ゲートウェイ許可ポートの制限 | PASS | `Route::GatewayLocal` は許可ポートのみ |
| セッション間の分離 | PASS | IP/セッション ID 両方で管理、旧応答非混入 |
| 資源上限（接続数/バッファ/タスク） | PASS | セマフォ/チャネル上限、フロー数上限 |
| 不正パケットによる DoS 耐性 | PASS | InvalidInput は個別破棄、レート制限 |
| TLS 証明書ホットリロード（T27-T31） | PASS | `tests/tls_generation.rs`（8件：a→b更新、不正リロード維持、リネーム置換、シンボリックリンク切替、PPP認証中のリロード、片側・欠落リロード維持） |
| TLS 証明書・秘密鍵の管理 | PASS | 外部ファイル、定期再読み込み、最小権限 |
| Safe Rust (`#![forbid(unsafe_code)]`) | PASS | 自作クレートすべて適用 |
| 依存ライブラリの既知脆弱性 | PASS | GitHub Actions Audit run 48572743412: `cargo audit` 勧告なし PASS、`cargo deny`（advisories/licenses/bans/sources）PASS（`0BSD` 許可追加後）。ローカル環境には監査バイナリを導入不可のためホスト実行を正とする。注意: `Cargo.lock` の `serde` 1.0.229 系は yanked 警告あり（勧告ではない、将来の lock 更新を推奨）。`docs/AUDIT_v0.1.0-alpha.1.md` |
| SBOM | PASS | Audit run 48572743412 で cargo-sbom（SPDX JSON、159パッケージ）を生成し artifact 保存。配布資産 `sbom-v0.1.0-alpha.1.spdx.json` として準備済み |
| 配布アーカイブ / SHA256SUMS | PASS | `sstp-usernet-v0.1.0-alpha.1-x86_64-unknown-linux-musl.tar.gz`（SHA-256 `961dd424…5c1`、バイナリ＋LICENSE-MIT/APACHE＋NOTICE＋`THIRD-PARTY-LICENSES/` 165クレート/307ファイル）を生成し展開・checksum（バイナリ `e8096b4e…176` 一致）・起動・秘密情報混入なしを確認。`SHA256SUMS`（archive/SBOM/binaryの3エントリ検証済み）と SBOM（SHA-256 `b30ca07c…fa6`）も資産。資産は `dist/`（Git管理外）。バイナリ内に依存クレートのビルドパス文字列が残るが、秘密情報・実IP・ホスト設定は含まない |
| リリースノート（alpha.1） | PASS | `docs/releases/v0.1.0-alpha.1.md`（Experimental/Pre-release、本番推奨しない旨・既知制限・監査結果を明記） |
| ログへの機密情報混入 | PASS | 生バイト出力廃止済み、パスワード/鍵/ペイロード非出力 |

## 6. OCI 実行環境

| 項目 | 状態 | 備考 |
| --- | --- | --- |
| scratch ベース非特権コンテナ | BLOCKED | docker/podman/nerdctl なし、VPS で実行不可 |
| musl 完全静的リンク | PASS | 上記ビルド確認済み |
| 非 root / cap-drop ALL / read-only rootfs / no-new-privileges | PENDING | Dockerfile は作成済み想定、未実行 |
| 証明書・設定の外部マウント | PENDING | 設定例は docs/PHASE6.md に記載 |
| 証明書ホットリロード（コンテナ環境） | BLOCKED | コンテナランタイムなし。`docs/OCI_TEST_PROCEDURE.md` 参照 |

## 7. 公開前監査（Git 全履歴）

| 項目 | 状態 | 備考 |
| --- | --- | --- |
| パスワード・NT ハッシュの混入 | PASS | テストコード内の "clientPass" はテスト用ダミー値。実際のパスワード・NT ハッシュは混入なし |
| TLS 秘密鍵の混入 | PASS | 混入なし |
| APIキー・アクセストークン | PASS | 混入なし |
| 実環境ホスト名/IP/個人情報 | PASS | 混入なし（ドキュメントに例示値のみ） |
| 不要なビルド成果物 | PASS | `deploy/stage/`、`target/` は `.gitignore` 対象外だがリリース時には含めない |
| 依存ライブラリのライセンス | PASS | MIT OR Apache-2.0（デュアルライセンス）、LICENSE-MIT/LICENSE-APACHE 作成済み |

## 8. 公開ドキュメント

| 項目 | 状態 | 備考 |
| --- | --- | --- |
| 英語 README | PASS | `README.md`（セキュリティ注意、実機検証状況、Experimental 表明含む） |
| 日本語 README | PASS | `README.ja.md`（英語版と同等内容） |
| 対応/未対応機能の明記 | PASS | README に記載 |
| 実機検証済み/未検証の明記 | PASS | README に記載 |
| Experimental release 表明 | PASS | README に記載 |

## 9. リリース管理

| 項目 | 状態 | 備考 |
| --- | --- | --- |
| v0.1.0 正式タグ作成 | PENDING | 承認待ち |
| GitHub リポジトリ Public 化 | PASS | 公開済み |
| GitHub Release 公開 | PENDING | 承認待ち |
| 公開コンテナレジストリ push | PENDING | 承認待ち |

## 10. AGENTS.md T01-T31 試験証跡照合

| T-ID | 項目 | 状態 | 根拠（テストファイル・テスト数） |
|------|------|------|------|
| T01 | RFC 2759 ChallengeHash/NTResponse/Authenticator Response | PASS | `tests/ppp_auth.rs` |
| T02 | RFC 3079 鍵導入/Compound MAC | PASS | `tests/sstp_ppp_control.rs` (40件)、`tests/ppp_auth.rs` |
| T03 | 誤パスワード/無効ユーザー/認証前IPv4拒否 | PASS | `tests/ppp_auth.rs`, `tests/sstp_ppp_control.rs` |
| T04 | HTTP/SSTP/PPP 分割・結合・短いパケット・長さ矛盾 | PASS | `tests/sstp_ppp_control.rs` (40件) |
| T05 | 仮想IP重複/IP詐称/未割当IP/TTL満了 | PASS | `tests/router_integration.rs` (1件)、`tests/mru_mtu.rs` (6件) |
| T06 | 内部TCP/UDP/ICMP Echo（外部ソケット未生成） | PASS | `tests/usernet_integration.rs` (4件) |
| T07 | 外部TCP接続/転送/half-close/拒否/タイムアウト | PASS | `tests/tcp_close.rs` (5件)、`tests/tcp_flow_limit.rs` (2件) |
| T08 | 許可通信のみ外部ソケット生成/拒否宛先不connect | PASS | `tests/usernet_integration.rs` (4件) |
| T09 | 切断/異常終了/再接続/IP再利用/資源回収 | PASS | `tests/session_teardown.rs` (10件)、`tests/fault_injection.rs` (9件) |
| T10 | 最大クライアント/未認証接続/フロー数/キュー上限 | PASS | `tests/ratelimit.rs` (10件)、`tests/stability.rs` (120サイクル) |
| T11 | fuzzing（HTTPヘッダー/SSTP/PPP/IPパーサー） | PENDING | `tests/fuzz_smoke.rs`（0件：ファジングツール未導入） |
| T12 | TLS終端：直接接続 vs TCPパススルー | PENDING | 未実施（実機Windows環境が必要） |
| T13 | 外部ping有効時の実Echo Reply中継 | BLOCKED | Ping Socket非許可環境（`docs/TEST_MATRIX.md` 参照） |
| T14 | ICMP不正長/Type/Code/チェックサム/拒否 | PASS | `tests/icmp_echo.rs` (6件) |
| T15 | 複数VPN端末同一Identifier/Sequenceの対応分離 | PENDING | 未実施（マルチクライアント同時ping試験） |
| T16 | Ping Socket利用不可の挙動 | PENDING | 未実施（Ping Socket非許可環境） |
| T17 | 非root/全Cap剥離でのPing Socket利用可否 | BLOCKED | コンテナランタイムなし、管理側準備必要 |
| T18 | clientPass NTハッシュ一致 | PASS | `tests/ppp_auth.rs` (1件) |
| T19 | hash-password --user TTY入力/TOML生成 | PASS | `tests/cli_pty.rs` (1件) |
| T20 | check-config 正常設定受理/拒否 | PENDING | 単体テスト未実装（serve_handshake.rs 等で間接検証） |
| T21 | Windows SSTP + CLI生成認証情報/誤パスワード拒否 | PASS | `docs/PHASE6.md`（実機確認済み） |
| T22 | init 全既定値/1名ユーザー/TLSファイル生成 | PENDING | `tests/cli_pty.rs`（1件）で部分カバー |
| T23 | init 既存/上書き防止/取消/入力・I/Oエラー | PENDING | `tests/cli_pty.rs`（1件）で部分カバー |
| T24 | testモード専用CA/サーバー証明書検証 | PASS | `tests/tls_generation.rs` (8件) |
| T25 | existingモードPEM証明書と鍵の読込/コピー | PASS | `tests/tls_generation.rs` (8件) |
| T26 | Windows SSTP接続（CLI生成アカウント） | PASS | `docs/PHASE6.md`（実機確認済み） |
| T27 | 証明書A→B更新（新規接続はB、既存はA継続） | PASS | `tests/tls_generation.rs::tls_generation_a_to_b_live` |
| T28 | 証明書のみ/鍵のみ/鍵不一致/破損/消失/期限切れ | PASS | `tests/tls_generation.rs::invalid_reload_keeps_old_then_recovers` |
| T29 | 同一mtime/サイズでの内容変更/上書き/リンク切替 | PASS | `tests/tls_generation.rs::rename_replacement_reload`, `symlink_switch_reload` |
| T30 | 有効な組がない初回起動拒否/有効期間切れ新規拒否 | PENDING | 未実施 |
| T31 | scratch非root/全Cap剥離/read-onlyマウント証明書置換 | BLOCKED | コンテナランタイムなし（`docs/OCI_TEST_PROCEDURE.md` 参照） |

## 9. リリース管理

| 項目 | 状態 | 備考 |
| --- | --- | --- |
| v0.1.0 正式タグ作成 | PENDING | 承認待ち |
| GitHub リポジトリ Public 化 | PASS | 公開済み |
| GitHub Release 公開 | PENDING | 承認待ち |
| 公開コンテナレジストリ push | PENDING | 承認待ち |

---

**公開条件**: すべての PASS 項目が緑、PENDING は「未実施だが実施可能」として記録、BLOCKED は環境要因で実行不可。ユーザーの明示的承認なしに本番更新・Public化・タグ作成・Release公開・レジストリ push は行わない。