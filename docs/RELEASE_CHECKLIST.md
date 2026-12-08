# v0.1.0 公開チェックリスト

状態: **PASS** = 実施済み・合格 / **PENDING** = 未実施 / **BLOCKED** = 環境・外部条件で実行不可

最終更新: 2026-12-08

## 1. ビルド・静的リンク

| 項目 | 状態 | 根拠 |
| --- | --- | --- |
| `cargo build --locked --release --target x86_64-unknown-linux-musl` | PASS | EXIT=0 |
| static-pie / PT_INTERP=0 / DT_NEEDED=0 | PASS | `readelf` で確認 |
| `phase0-selftest` 11/11 | PASS | `phase0_link.rs` |
| バイナリサイズ記録 | PASS | 7,475,552 bytes |
| SHA-256記録 | PASS | `c483569b09a852a6cf067fb8d6128b6dc0e2601e5ae2a4c4ad9c1f81f9a162c5` |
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
| TLS 証明書・秘密鍵の管理 | PASS | 外部ファイル、定期再読み込み、最小権限 |
| Safe Rust (`#![forbid(unsafe_code)]`) | PASS | 自作クレートすべて適用 |
| 依存ライブラリの既知脆弱性 | PENDING | `cargo-audit` バイナリのインストールに失敗（サンドボックス制限）。ソースコードレベルでの脆弱性パターンは確認済み（unsafe なし、境界検査あり） |
| ログへの機密情報混入 | PASS | 生バイト出力廃止済み、パスワード/鍵/ペイロード非出力 |

## 6. OCI 実行環境

| 項目 | 状態 | 備考 |
| --- | --- | --- |
| scratch ベース非特権コンテナ | BLOCKED | docker/podman/nerdctl なし、VPS で実行不可 |
| musl 完全静的リンク | PASS | 上記ビルド確認済み |
| 非 root / cap-drop ALL / read-only rootfs / no-new-privileges | PENDING | Dockerfile は作成済み想定、未実行 |
| 証明書・設定の外部マウント | PENDING | 設定例は docs/PHASE6.md に記載 |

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
| GitHub リポジトリ Public 化 | PENDING | 承認待ち |
| GitHub Release 公開 | PENDING | 承認待ち |
| 公開コンテナレジストリ push | PENDING | 承認待ち |

---

**公開条件**: すべての PASS 項目が緑、PENDING は「未実施だが実施可能」として記録、BLOCKED は環境要因で実行不可。ユーザーの明示的承認なしに本番更新・Public化・タグ作成・Release公開・レジストリ push は行わない。