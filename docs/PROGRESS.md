# sstp-usernet — 開発進捗 (PROGRESS)

> 本ファイルは作業の永続化用。長時間作業・コンテキスト圧縮・別エージェントへの
> 引き継ぎを想定し、フェーズごとに更新する。秘密情報（本番パスワード、NTハッシュ、
> 秘密鍵）は絶対に記録しない。

- 最終更新：2026-12-05（新VPS移行：egress自動検出・musl設定をリポジトリ管理・CI 構築。CI run `47529747740` で 7/7 ジョブ **PASS**。`init` test証明書のDN欠陥を修正）
- 現在のフェーズ：**Phase 0〜2 完了 / Phase 3 完了 / Phase 4 進行中（R07a〜R07d・R08a・R08b-1・R08b-2・R08b-2a・R08c-1/1a/1b・R08c-2・R08c-2a・R08c-2a-1・R08d/R08d-1/R08d-1a・Phase 7a-3b-1 完了、Phase 5a BLOCKED、残: Phase7a-3c・Phase5/6・T09 全条件）**
- 第4セッション（2026-12-04）R08c-1 完了。第5セッション（2026-12-05）R08c-1a・R08c-1b・R08c-2 完了。RFC 1661 §5.8/§6.4（LCP Echo/Magic-Number）、§4.6（Restart Timer/Max-Configure）、RFC 1332/1877（IPCP）、MS-SSTP §2.2/§3（SSTP 制御属性・Status Info）との不整合を修正。R08c-2 で認証試行制限・未認証接続数制限・TLS 世代管理を実装。R08c-2a でハンドシェイク期限の分離・AuthLimiter・per-session MRU・TLS 試験を修正。R08c-2a-1 で未知ユーザーの短絡評価と sweep を修正。Phase 5a で独立クライアント実接続を試行（BLOCKED, docs/PHASE5.md）。R08d で外部 ICMP Echo を実装（実疎通は BLOCKED）。**Phase 7a-3b-1（CLI安全性の限定残修正）完了。次は Phase 7a-3c**。引き継ぎは `docs/HANDOFF.md` を参照。基準コミットは cc39e04（Phase 7a-3b-1）以降の docs コミット。開発環境は新VPSへ移行済み（詳細・新環境の値は `docs/HANDOFF.md` §6.1。旧環境の IP・パス・Ping Socket 可否を新環境へ引き継がない）。
- 対象：`AGENTS.md` v0.1（第5版）

## 1. 環境

| 項目 | 実測 |
| --- | --- |
| OS | Debian GNU/Linux 13 (trixie) |
| カーネル | 6.12.118+deb13-amd64 |
| CPU / メモリ / ディスク | 16 コア / 8 GiB / 空き 90 GiB |
| Rust | rustc 1.100.1, cargo 1.100.1, rustup 1.29.3 |
| ツールチェーン固定 | `rust-toolchain.toml` channel = 1.100.1, target = x86_64-unknown-linux-musl |
| musl | `musl-gcc` あり, `/usr/lib/x86_64-linux-musl` あり, target インストール済 |
| C/C++ | gcc 14.2.0, clang, cmake 3.31.6, make, perl |
| 実行ユーザー | uid=1001(makoto), **CapEff=0（非特権）** |
| コンテナランタイム | **docker / podman なし（→ コンテナ試験は BLOCKED）** |
| Ping Socket | `/proc/sys/net/ipv4/ping_group_range = 1 0`（空範囲 → **この環境では Ping Socket 不可**） |
| ネットワーク | crates.io / static.crates.io 到達可 |
| Git | プロジェクトルートに `git init` 済（ローカルのみ） |

> **注記（2026-12-05 環境移行）**: 上表は旧開発環境（Debian 13、8 GiB RAM）の実測値。開発環境は新VPS（Ubuntu 24.04 系、RAM 約 1 GiB、Swap 2 GiB、Rust 1.100.1）へ移行した。新環境の値・低メモリ設定・再確認手順は `docs/HANDOFF.md` §6.1 を参照。旧環境の非ループバック IP（外部実通信用 `SSTP_TEST_EGRESS_IP`）と `ping_group_range` は新環境で再確認し、引き継がない。

## 2. 採用ライブラリ（Phase 0 実測でリンク・実行確認済）

| 部位 | 採用 | バージョン | 理由 |
| --- | --- | --- | --- |
| 非同期I/O | tokio | 1.54.1 | 標準API・タイマー・容量制限チャネル |
| TLS | rustls | 0.23.48 | 安全な標準構成 |
| TLS非同期 | tokio-rustls | 0.26.6 | tokio統合 |
| TLS暗号 | aws-lc-rs（rustls標準） | 1.19.0 (aws-lc-sys 0.47.0) | 公式musl対応 |
| PEM読込 | rustls-pemfile | 2.2.0 | 標準PEM |
| 証明書生成 | rcgen | 0.14.10 | `init`テストCA/サーバー証明書用 |
| ユーザーモードTCP/IP | netstack-smoltcp | 0.2.5（smoltcp 0.14.0 再輸出） | 生IP入出力API |
| 非特権Ping Socket | socket2 | 0.6.5 | `Protocol::ICMPV4` |
| MS-CHAPv2/鍵導出 | md4 | 0.10.2 | RFC 2759 のMD4 |
| 16進 | hex | 0.4.3 | NTハッシュ表記 |
| 非表示入力 | rpassword | 7.5.5 | TTY入力 |
| 秘密消去 | zeroize | 1.9.2 | 秘密データ消去 |
| 定時間比較 | subtle | 2.6.1 | 認証照合 |
| OS乱数 | getrandom | 0.3.4 | 暗号乱数 |
| 設定 | serde + toml | 1.0.229 / 0.8.23 | ローカル設定 |
| HTTPヘッダ | httparse | 1.10.1 | SSTP用HTTP |
| ログ | tracing + tracing-subscriber | 0.1.44 / 0.3.23 | 一方式 |
| 非同期trait | futures-util | 0.3.34 | netstack Sink/Stream駆動 |

ライセンス・推移依存・既知脆弱性は Phase 7 で `cargo audit`/`cargo deny` により確認する（未実施）。

## 3. フェーズ進捗

| Phase | 内容 | 状態 | 合格条件 |
| --- | --- | --- | --- |
| 0 | 依存候補・musl静的リンク・実API呼び出し | **合格** | 単一musl静的バイナリで各ライブラリの実APIを実行し成功 |
| 1 | ユーザーモードNAT独立PoC（TCP/UDP中継 + Ping Socket） | **合格** | TUNなしでTCP/UDP中継、Ping可/不可の縮退（実Echoは環境BLOCKED） |
| 2 | MS-CHAPv2・鍵導出・Crypto Binding・hash-password | **合格** | RFC 2759/3079、MS-SSTP Compound MAC（SHA256/SHA1）、hash-password PTY |
| 3 | TLS・証明書ホットリロード・HTTP・SSTP・PPP・init | **進行中** | config/check-config/TLSホットリロード+init 完了。SSTP/PPP/serve 未着手（T04/T12 は PENDING） |
| 4 | 仮想ルーターとセッション管理 | 未着手 | T05, T06, T09 |
| 5 | 結合 | 未着手 | 独立SSTPクライアントで確認 |
| 6 | Windows互換性・SNI | 未着手（**Windows実機 BLOCKED**） | T21, T26 |
| 7 | 配布と堅牢化 | 未着手 | fuzzing, audit, 非特権コンテナ |

## 4. Phase 0 の実行記録

実装：
- `src/lib.rs`（`#![forbid(unsafe_code)]`, `phase0` モジュール公開）
- `src/phase0.rs`：11項目の自己試験（tokio, getrandom/subtle/zeroize, md4, httparse,
  serde/toml, rcgen, rustlsハンドシェイク, smoltcp wire, netstack-smoltcp,
  socket2 ICMPv4, rpassword リンク）
- `src/main.rs`：CLI骨格（`--version`, `--help`, 開発用 `phase0-selftest`）
- `tests/phase0_link.rs`：同じ自己試験を統合テストとして実行

実行コマンドと結果：
- `cargo build` → 成功
- `cargo test` → 1 passed（phase0_dependencies_link_and_run）
- `cargo fmt --all -- --check` → clean
- `cargo clippy --locked --all-targets -- -D warnings` → 警告なし
- `cargo build --release --target x86_64-unknown-linux-musl` → 成功
- `target/.../sstp-usernet phase0-selftest` → **11/11 PASS, exit=0**
- `file` → `ELF 64-bit ... static-pie linked, stripped`
- `readelf -lW | grep interp` → なし（no PT_INTERP）
- `readelf -dW | grep needed` → なし（no DT_NEEDED）
- `ldd` → `statically linked`

遭遇したAPI差異（修正済、記録）：
- rustls 0.23: `with_safe_default_protocol_versions()` は `Result` を返す。
- rcgen 0.14: `generate_simple_self_signed` の戻り値は `CertifiedKey { cert, signing_key }`。
- smoltcp 0.14: `Ipv4Packet::set_header_len` は**バイト数**（20）を渡す（内部でwords化）。
  `set_src_addr`/`set_dst_addr` は `Ipv4Address` を値で取る。チェックサムは `checksum()` が
   stored field を返すため `fill_checksum()` を使う。
- netstack-smoltcp 0.2.5: `StackBuilder::build()` は
  `(Stack, Option<Runner>, Option<UdpSocket>, Option<TcpListener>)`。Stack は `Sink<Vec<u8>>` +
  `Stream<Item=Result<Vec<u8>>>`。Runner を spawn する必要がある。

## 4b. Phase 1 の実行記録（ユーザーモードNAT PoC）

実装：
- `src/poc_phase1.rs`：TUN/TAP不使用の独立PoC。
  - UDP中継：生IPv4/UDP投入 → netstack `UdpSocket` が `(payload, src=client, dst=target)` を
    表面化 → フロー単位のOS UDPソケットへ中継 → 実エコー応答 → `(reply, target, client)` を
    `WriteHalf` へ投入 → 生IPv4/UDP応答が `Stack` から出力。ヘッダ・ペイロード一致を検証。
  - TCP中継：生IPv4 TCP SYN → SYN-ACK → ACK でハンドシェイク完了 → `TcpListener` が
    `TcpStream` を accept → OS `TcpStream::connect` → サーバの greeting を `TcpStream` へ書込 →
    生IPv4 TCP として出力。OS→仮想方向のバイト中継を検証。
  - ICMP：`socket2` で非特権ICMPv4データグラムソケット生成を試行（本環境は Permission denied）。
- `src/main.rs`：`phase1-poc` サブコマンド追加。`tests/phase1_poc.rs`：統合テスト。

重要なAPI知見（Phase 1で判明）：
- netstack `UdpMsg = (payload, src, dst)`。`WriteHalf` は第1アドレスを送信元としてIPを組むため、
  応答は `(reply, target, client)` のように送信元/宛先を逆にして渡す。
- `TcpStream::local_addr()` = VPNクライアント、`remote_addr()` = 外部宛先（TUN観点の命名）。
- smoltcp 0.14 wire: `ChecksumCapabilities` は `smoltcp::phy`。`Ipv4Repr{src_addr,dst_addr,next_header,
  payload_len,hop_limit}`。低レベル構築は `Packet::new_unchecked` + setter + `fill_checksum` が確実。
  `TcpSeqNumber(pub i32)`。TCPデータはハンドシェイク完了（生ACK送信）まで送出されない。

実行コマンドと結果：
- `cargo test` → phase0 + phase1 の2統合テストとも 1 passed
- `cargo fmt --all -- --check` → clean
- `cargo clippy --locked --all-targets -- -D warnings` → 警告なし
- `cargo build --release --target x86_64-unknown-linux-musl` → 成功（static-pie, no PT_INTERP/DT_NEEDED）
- `sstp-usernet phase1-poc`（musl静的バイナリ）→ **3/3 PASS**
  - udp-relay PASS（raw UDP in -> OS echo -> raw UDP out verified）
  - tcp-relay PASS（SYN/SYN-ACK/ACK -> accept -> OS connect -> greeting out verified）
  - icmp-socket PASS（環境のためソケット生成不可を記録、APIはリンク・呼出済）

Phase 1の限界（次段階で解消）：
- TCPは OS→仮想方向（greeting）を実証。仮想→OS方向と全二重・half-close・EOF は実クライアント
  を用いる Phase 4/5 で検証する。
- 外部ICMP実Echoは本環境で不可（BLOCKED）。`auto` 縮退と `enabled` エラー相当の挙動は
  Phase 3/4 で本実装の設定経路とともに検証する。

## 4c. Phase 2 の実行記録（MS-CHAPv2・鍵導出・Crypto Binding・hash-password）

実装：
- `src/auth.rs`：NTハッシュ（MD4(UTF-16LE)）、`nt_password_hash_hash`、ユーザー名/パスワード
  検証、定時間比較、16進パース/整形、秘密消去。
- `src/mschapv2.rs`：ChallengeHash、DES鍵パリティ展開、`challenge_response`（NT-Response）、
  `generate_authenticator_response`/`verify_authenticator_response`、`verify_nt_response`。
- `src/mppe.rs`：`master_key`（RFC3079 GetMasterKey）、`asymmetric_start_key`
  （GetAsymmetricStartKey, IsSend/IsServer）。
- `src/crypto_binding.rs`：PRF+（HMAC-SHA256/SHA1）、CMK、Compound MAC、定時間verify。
- `src/main.rs`：`hash-password --user NAME`（rpassword非表示二度入力、TOML断片をstdoutのみ、
  秘密はファイル/ログに出さない）。
- テスト：単体（auth/mschapv2/mppe/crypto_binding）＋ `tests/phase2_auth.rs`（T03系）。

主なAPI知見：
- RustCrypto DESは8バイト鍵を要求。RFCの7バイト鍵はパリティ挿入で8バイトへ展開する
  （`expand_des_key`）。`des::Des` + `BlockEncrypt`。
- MS-SSTPのCompound MAC入力は「Call Connected 112バイト（MACとPaddingを0化）」。
  SHA256: MAC=[80..112]。SHA1: padding=[68..80]+[100..112], MAC=[80..100]。
- HLAK(server)=MasterReceiveKey|MasterSendKey（各16バイト）。CMK=PRF+(HLAK,seed,len)。

実行コマンドと結果：
- `cargo test` → 13 lib + 2 phase2 + phase0 + phase1 すべて ok
- `cargo test --target x86_64-unknown-linux-musl` → すべて ok（暗号がmuslで動作）
- `cargo fmt --all -- --check` → clean
- `cargo clippy --locked --all-targets -- -D warnings` → 警告なし
- `cargo build --release --target x86_64-unknown-linux-musl` → 成功
- PTY (`script`) で `hash-password --user alice`（clientPass）→
  `nt_hash = "44ebba8d5312b8d611474411f56989ae"`（T18一致）、不一致は exit=1・TOML非出力、
  不正ユーザー名は exit=2。static musl でも同一結果。

## 4d. Phase 3 の進捗（config・check-config・TLSホットリロード）

実装：
- `src/config.rs`：`Config` スキーマ（`deny_unknown_fields`）、既定値、`ResolvedConfig::load`
  （listen/subnet/pool/dns/mru/icmp_echo/CIDR 検証、相対パス解決）。単体テスト5件。
- `src/users.rs`：`users.toml` 読込・検証（ユーザー名規則、nt_hash 32hex、固定IP重複/サブネット）。
  単体テスト6件。
- `src/tls.rs`：`TlsGeneration`（ServerConfig+leaf DER+SHA-256+世代番号）、`TlsStore`
  （`RwLock<Arc<..>>`）、`reload`（内容ハッシュ変化時のみ再構築・失敗時旧世代維持）、
  `spawn_reloader`（30秒既定ポーリング、レート制限ログ）、`file_fingerprint`。
  単体テスト3件（世代入替・失敗時維持・初期無効拒否・**LIVE TLSハンドシェイクで新旧証明書を確認**）。
- `src/main.rs`：`check-config --config PATH`（設定/ユーザー/TLSペア検証、ソケット非生成、秘密非出力）。

実行結果：
- `cargo test` → 27 lib + phase0/1/2 統合すべて ok
- `cargo clippy --locked --all-targets -- -D warnings` → 警告なし
- `cargo fmt --all -- --check` → clean
- `check-config` CLI：欠損/引数不足で非ゼロ終了・秘密非出力を確認

未達（Phase 3 残）：
- `init` 対話（T22〜T26）、SSTP HTTP/パケット/状態（T04, T12）、PPP LCP/IPCP 統合、
  `serve` 配線、T31（コンテナ）は BLOCKED。

## 4e. Phase 3 追加（init、T22〜T25）

実装：
- `src/init.rs`：`InitOptions`/`CertMode`、`generate()`（新規ディレクトリのみ・0700、
  secret 0600・公開 0644、`create_new` で上書き防止、失敗時クリーンアップ、書込前に
  ユーザー名/パスワード検証、書込後に check-config 相当のローカル検証）、
  `run_interactive()`（既定値・必須はユーザー名＋パスワード二度入力）。
  test モードは rcgen で専用CA＋サーバー証明書（別鍵、CA鍵は非保存、test-ca.crt は DER）。
- `src/main.rs`：`init [--output-dir PATH]` 追加。
- 単体テスト4件（test 生成＋check-config 相当検証、既存dir拒否、既存ファイル非上書き、
  existing モード複製）。

実行結果：
- PTY で `init --output-dir`（既定＋alice/clientPass）→ 5ファイル生成、
  dir 0700 / secret 0600 / 公開 0644、check-config OK、test CA SHA-256 表示、T18 ハッシュ。
- `cargo test` 31 lib + 統合 ok、clippy -D warnings clean、fmt clean。

未達（Phase 3 残）：
- SSTP HTTP/パケット/状態（T04, T12）、PPP LCP/IPCP 統合、`serve` 配線、T31（コンテナ）は BLOCKED。

## 4f. Phase 3 追加（SSTP フレーミング、T04）

実装：
- `src/sstp.rs`：HTTP ヘッド解析（httparse、`SSTP_DUPLEX_POST` 検証、Content-Length 重複拒否、
  64KiB 上限、ヘッダ数制限）、SSTP パケット/属性の解析・生成（version/C/length/type/numattr、
  属性ID/長さの境界検査、最大属性数/パケット長）。全入力は Err（panic なし）。
- 単体テスト10件（往復、短文、版本不一致、長さ超過、属性超過、属性数上限、HTTP 正常/誤method/
  重複CL/Partial）。

実行結果：
- `cargo test` 41 lib + 統合 ok、clippy -D warnings clean、fmt clean。

未達（Phase 3 残）：
- PPP LCP/IPCP 統合、`serve` 配線、SSTP 状態機械の結合、T12、T31（コンテナ）は BLOCKED。

## 4g. Phase 3 追加（PPP フレーミング、T04）

実装：
- `src/ppp.rs`：PPP フレーム分割、LCP 解析/生成（Code/Id/Length/data 境界）、
  IPCP Configure 解析（IP-Address オプション抽出・未知/不正オプションは Err）、
  IPCP Ack 生成、CHAP 解析/生成（ValueSize/Value/Name 境界）、Success 生成。
- 単体テスト7件（LCP往復/短文/長さ超過、IPCP Ack往復/不正オプション、CHAP+MS-CHAPv2検証、CHAP値超過）。

実行結果：
- `cargo test` 48 lib + 統合 ok、clippy -D warnings clean、fmt clean。

未達（Phase 3 残）：
- `serve` 配線、SSTP 状態機械と PPP の結合、T12、T31（コンテナ）は BLOCKED。

### 4j. R03 対応 + PPP 結合（2026-12-04）

- **R03-01 HTTP 200**: HTTP 解析後、SSTP 前に `HTTP/1.1 200 OK` + `Content-Length: 18446744073709551615` を返す。HTTP 確立と SSTP 確立を別状態に。
- **R03-02 Call Connect Request 実受信**: 残余バイトを消費し、分割/結合対応で Request を解析、Encapsulated Protocol ID=PPP を検証、正当時のみ Ack（接続固有 Nonce）。不正 Request は Nak/Abort。
- **R03-03 独立クライアント試験**: `tests/serve_handshake.rs` を独立実装に（HTTP を手動解析、MS-SSTP §4.1 の固定 Request バイト列、Ack バイト列を手動検証、sstp モジュール不使用）。順序違反（Request 前 Ack 不出、Call Connected 先行拒否）も試験。
- **R03-04 制限**: `Semaphore(max_clients)` で同時接続上限、`handshake_timeout_sec` の絶対期限（read ごとに延長しない）、accept エラーは 100ms バックオフ、shutdown で reloader 停止、permit は RAII 解放。
- **R03-05 PPP 認証結合**: `src/serve.rs` に LCP 双方交渉→MS-CHAPv2（Challenge/Response/Success+Authenticator Response）→MPPE MasterKey/HLAK→Call Connected Crypto Binding 検証（**受信 wire bytes** の MAC フィールド 0 化、証明書は接続時 TLS 世代の leaf）→IPCP 双方交渉/Ack→`SessionGate` 全条件成立。`tests/ppp_auth.rs` が LCP〜IPCP 完走を実測（gate 成立後、data path 未配線で fail-closed）。
- 到達: TCP→TLS(通常検証)→HTTP 200→Call Connect Ack→PPP LCP→MS-CHAPv2 認証成功→Crypto Binding 検証成功→IPCP Ack→SessionGate 成立。
- 未達(PENDING): IPv4 データ転送（Phase 4 の router/usernet 結合）、user 多重接続拒否/IP 予約の原子性、認証試行制限、T12/T04 状態順序。
- 実測: host/musl `cargo test` ok（74 lib + serve_handshake 3 + ppp_auth 1 + phase0/1/2）、clippy -D warnings clean、fmt clean、musl static-pie 6,896,768B、no PT_INTERP/DT_NEEDED、phase0 11/11・phase1 3/3。

### 4k. R04 対応（2026-12-04）

- **R04-04 IP Allocator/Registry**: `src/session.rs` に `IpAllocator`（固定IP除外・動的プール）と `SessionRegistry`（ユーザー/IP一意・Session ID・RAII `Reservation`・Dropで解放）。単体試験5件（別ユーザー別IP、同一ユーザー拒否、固定IP除外、枯渇拒否、解放後再利用）。
- **R04-01 LCP**: サーバーConfigReqにAuthentication-Protocol(03 05 C2 23 81=MS-CHAPv2)追加。クライアントConfigReq Ack後、**自ConfigReqへのAck(id=1)を待ってから**CHAPへ。未AckならCHAP送信しない。
- **R04-02 CHAP**: Response Identifier照合(cr.id==2)、ユーザー名を厳格UTF-8（lossy禁止）。
- **R04-03 Crypto Binding**: CallConnected 112B・属性値100Bを厳格検証（範囲外アクセス防止）。
- **R04-05 IPCP**: 予約済みIPのみ正当。0.0.0.0/相違IP要求には予約IPをNak。正当要求のみAck。
- **R04-06 Gate**: `with_unique_ip_reserved` は実予約からのみ。`SessionGate`は予約ハンドルと共łościで成立。認証・CB・LCP・IPCP・予約・!closingの論理積。
- 実測: host/musl test ok（75 lib + serve 3 + ppp_auth 1 + phase0/1/2）、clippy/fmt clean、musl static-pie 6,925,440B、no PT_INTERP/DT_NEEDED、phase0 11/11・phase1 3/3。
- 未達(PENDING): **Phase 4 仮想ルーター（L3転送）・ユーザーモードNAT結合・ICMP中継**、IPv4データパス、T05/T06/T07/T08/T09/T10、R04-07 タスク/期限管理の完全版。

### 4l. R04b 対応（2026-12-04）

- **IPCP状態機械**: サーバー側Ack(id=3)はIdentifier＋全オプション内容を照合。クライアント0.0.0.0/相違IP要求には予約IPをNakし交渉継続、正当再RequestでAck。**双方Ack成立時のみipcp_opened**。DNS(Primary/Secondary)通知、有限再試行＋絶対期限。
- **LCP状態機械**: サーバー側Ack(id=1)は要求オプション全体(MRU+AuthProto)を照合。成立前にCHAP送信しない。
- **SessionGate/Reservation**: `with_unique_ip_reserved(alive)` は予約からのみ。Gateは`reservation_alive`を検査、予約Dropで即時転送失効。`session_id()`取得可。未予約から転送可能Gateを生成不可。
- **IpAllocator軽量化**: プール全展開を廃止（start/end/fixed/usedで走査）。大プールでもメモリ非比例。
- **認証スナップショット**: UsersFile+Allocatorを起動時にArcで全接続共有（接続ごとの再読込廃止）。証明書ホットリロードは維持。
- **試験**: session単体8件（別IP/同一ユーザー/固定除外/枯渇/再利用/Gate予約連動/大プール/**並行予約競合なし**）。serve_handshake 3件・ppp_auth 1件維持。
- 実測: host/musl test ok（78 lib + serve 3 + ppp_auth 1 + phase0/1/2）、clippy/fmt clean、musl static-pie 6,925,440B、no PT_INTERP/DT_NEEDED、phase0 11/11・phase1 3/3。
- 未達(PENDING): **Phase 4 仮想ルーター・NAT・ICMP中継**、IPv4データパス、T05〜T10、R04b-1/2 の Nak/欠落Ack の scripted 負試験（一部）。

### 4m. R04d + Phase 4a ルーター（2026-12-04）

- **DNS値照合**: IPCPのDNS要求を値で個別検証（0.0.0.0/相違値→Nak、未設定種別→Reject、Primaryのみ許容）。
- **router.rs（Phase 4a）**: `Router`（session_id→(ip,tx)）で内部IPv4転送。送信元詐称拒否、IPv4/長さ/checksum/TTL/frag検証、client_to_client、ルーター自身ICMP Echo、TTL減算+checksum更新、未割当/予約dstの外部流出防止、内部転送に外部ソケット非生成。RAII `Registration`で切断即時登録解除。
- **router単体試験6件（PASS）**: forward_between_sessions_with_ttl_and_checksum（TTL64→63, checksum更新）、router_local_icmp_echo、spoofed_source_rejected、client_to_client_disabled_drops、unassigned_dst_dropped、registration_drop_unregisters_and_ip_reused。
- 実測: host/musl test ok（78 lib + router 6 + ppp_neg 5 + serve 3 + ppp_auth 1 + phase0/1/2）、clippy/fmt clean、musl static-pie 6,933,632B sha256 93aa088e…f44d1、no PT_INTERP/DT_NEEDED。
- **PENDING**: 2本の完全TLS/SSTP/PPPセッション間での実パケット転送試験（router単体は raw IPv4 の転送を実証、TLS統合は未）、serveへのrouter結合（data path配線）、外部NAT（Phase 4b）、T05/T06/T09。
- 注意: ネットワーク名前解決が不安定なため cargo は `--offline` で実行（依存はキャッシュ済）。

### 4n. R05 ルーター修正 + serve結合（2026-12-04）

- **ICMP Echo Reply修正**: `build_icmp_echo_reply` が受信bodyをコピー（Identifier/Sequence/payload保持）、Type=EchoReply、ICMP checksum再計算、IPv4 addr反転+checksum再計算。routeでICMP長/Type/Code/checksum検証、不正は応答しない。
- **Session ID統合**: `Router::register(sid, ip, tx)` がReservationのsession_idを使用（独自next_sid廃止）。登録は正当なReservation/network_readyを前提。RAII `Registration`で切断即時解除。
- **IPv4検証/MTU**: total_len==実長、余分データ非転送、mru超過拒否、frag/checksum拒否、送信元詐称拒否。Routerがmru/subnet保持、宛先分類（自身/内部/未割当/外部/拒否）。
- **serve結合**: run/run_onで共有`Router`生成。`connection`末尾のfail-closedを`run_session`に置換（登録→bounded mpsc→read_frame_asyncでIPv4をrouter.route→writer がSSTP Data送信）。established接続にhandshake期限を適用しない。Abort/Disconnectで終了。
- **試験**: router単体6件 PASS（forward TTL/checksum, local icmp, spoof, c2c, unassigned, drop/reuse）。`ppp_auth` は確立セッション維持（timeout）を確認。
- 実測: host/musl test ok、clippy/fmt clean、musl static-pie 6,982,784B sha256 ba5102f4…48a8a、no PT_INTERP/DT_NEEDED。
- **PENDING**: 2本の完全TLS/SSTP/PPPセッション間実転送の統合試験（router単体は raw IPv4 を実証、統合試験は解析バグで未達→未コミット）、外部NAT(Phase 4b)、T05/T06/T09、DNS/誤MAC/IPCP Ack欠落の独立試験。

### 4o. R05b 2セッション実転送 成功（2026-12-04）

- **統合試験の根本原因**: `read_ppp()` は PPP Protocol Field を除去済みで IPv4 を返すのに、試験が `ra[2..]` と二重除去し IPv4 ヘッダを破損→`Ipv4Packet::new_checked` が Err。修正: `ra`/`rb` をそのまま使用。
- **run_session終了処理**: 共通cleanup（`drop(reg)`で登録解除→配送停止、`drop(rx)`でwriter停止、join）。early returnでもdetachを残さない。Gate `network_ready()`成立を登録前に確認。
- **統合試験 `tests/router_integration.rs`（PASS）**: 同一serveに Alice/Bob 2アカウントで実TCP/TLS/SSTP/PPP接続、認証+Crypto Binding+IPCP完了。
  - 割当IP: Alice=10.100.0.100, Bob=10.100.0.101（動的プール先頭2つ）
  - Alice→Router ICMP Echo（id=0x1234, seq=0x5678, 56B非ゼロpayload）→ EchoReply 一致、checksum検証
  - Alice→Bob ICMP Echo（TTL64→63, checksum更新）、Bob→Alice Reply（TTL63）
  - 送信元詐称（src=Bob を Alice から）→ 破棄（Bob受信なし）
- 実測: host/musl test ok（統合1含む）、clippy/fmt clean、musl static-pie 6,982,784B sha256 bc5b05bb…ddb2、no PT_INTERP/DT_NEEDED、phase0 11/11・phase1 3/3。
- **PENDING**: UDP/TCPアプリ実転送、双方向MRU、宛先MRU、SSTP Echo/DisconnectAck、PPP LCP Echo/Terminate、認証試行制限、外部NAT(Phase 4b)、T05/T06/T09、DNS/誤MAC/IPCP Ack欠落の独立試験。

### 4p. R06 Phase 4b ACL + 統合試験修正（2026-12-04）

- **acl.rs（R06-3）**: 外部宛先ACL。loopback/link-local/unspecified/broadcast/multicast/仮想サブネット/server_ipは常に禁止。deny_cidrs優先、allow_cidrs明示許可、allow_publicはグローバルユニキャストのみ（private/CGNATは明示許可必要、is_private()だけに依存しない）。単体5件 PASS。
- **router_integration修正（R06-1）**: payloadは62バイト（コメント修正）。Bob→Aliceは正しいEcho Reply（Type=0, id/seq/payload一致）。内部UDP/TCPパケット双方向転送を追加（生パケット転送、アプリ通信とは区別）。
- 実測: host/musl test ok（acl 5 + 統合1含む）、clippy/fmt clean、musl static-pie 6,982,784B sha256 3d385704…0ca9、no PT_INTERP/DT_NEEDED。
- **PENDING**: セッション単位netstack-smoltcp（usernet.rs）、外部TCP/UDP中継、実通信統合試験（usernet_integration.rs）、外部ICMP Echo、T07/T08/T09/T10。ループバック禁止の本番ACLを緩めない。試験環境に非ループバックIPv4が無ければBLOCKED記録。

### 4q. R06b usernet結合（2026-12-04）

- **環境**: 非ループバックIPv4 `192.168.3.230/24`（eth0）を確認。実OSソケット試験に使用可能。
- **usernet.rs**: セッション単位 netstack-smoltcp（StackBuilder tcp/udp）。stack出力→PPP tx、外部ACL通過IPv4→stack、TCP中継（TcpListener→OS connect→copy_bidirectional）、UDP中継（ReadHalf/WriteHalf→OS UDP→応答）。bounded mpsc、runner所有権、Dropでabort。
- **serve結合**: run_sessionで`Acl`＋`Usernet`生成。router.routeがErrの外部宛先を`external_dst`で判定しACL通過分のみnat.inject。
- 実測: host/musl test ok、clippy/fmt clean、musl static-pie 7,122,048B sha256 24976067…616e、no PT_INTERP/DT_NEEDED、phase0 11/11。
- **PENDING**: 外部TCP/UDPの実通信統合試験（`usernet_integration.rs`は作成したが外部中継がタイムアウト→未達のため未コミット）。usernet単体はコンパイル・リンク済み、ACL単体PASS。外部実通信のデバッグが必要。

### 4r. R06c 外部UDP実通信 成功（2026-12-04）

- **根本原因修正**: (1) `nat.inject`にPPP Protocol Field(0x0021)が残りnetstackが拒否→`ppp[2..]`で生IPv4のみinject。(2) TCP外部接続先を`local`→`remote`に修正（poc_phase1実測: local=client, remote=external）。(3) `router.route().is_err()`フォールバックを廃止し`Router::is_internal`＋`external_dst`＋ACLで外部分類。
- **実通信試験 `tests/usernet_integration.rs`（PASS）**: 非ループバック`192.168.3.230`にOS UDP echoをbind、`/32`明示許可、認証済みSSTPセッション(Alice)から外部UDP送信→実Echo Reply受信→payload完全一致（src=192.168.3.230, dst=Alice IP）。
- 実測: host/musl test ok（外部UDP統合1含む）、clippy/fmt clean、musl static-pie 7,122,048B sha256 27b0340b…6b79、no PT_INTERP/DT_NEEDED。
- **PENDING**: 外部TCP実通信（remote修正済・未試験）、UDPフローテーブル（現状データグラム毎ソケット）、TCP Semaphore、JoinSet回収、双方向MRU、外部ICMP Echo、T07/T08/T09/T10。

### 4s. R06d 外部UDP可搬試験（2026-12-04）

- **可搬化**: `tests/usernet_integration.rs` の宛先を `SSTP_TEST_EGRESS_IP`（既定 192.168.3.230）から取得。試験ACLはそのIPの/32のみ許可（本番ACLバイパスなし）。
- **外部UDP実通信 PASS**（SSTPセッション経由、実OS echo、payload一致）。
- **PENDING**: 外部TCP実通信（TCPはnetstackとのハンドシェイクが必要）、UDPフローテーブル（同一フロー再利用・idle回収）、TCP Semaphore、JoinSet回収。usernet.rsはaf393a4の動作版（データグラム毎ソケット）を維持。
- 実測: host/musl test ok、clippy/fmt clean、musl static-pie 7,122,048B sha256 27b0340b…6b79、no PT_INTERP/DT_NEEDED。

### 4t. R06e 外部TCP実通信 成功（2026-12-04）

- `tests/usernet_integration.rs` に `external_tcp_via_sstp` 追加。`SSTP_TEST_EGRESS_IP`（既定 192.168.3.230）にOS TCP echoをbind、`/32`のみ明示許可（allow_public=false）。scripted clientが生TCPハンドシェイク（SYN→SYN-ACK解析→ACK→PSHデータ）を行い、netstack経由でOS echoへ中継、双方向payload完全一致を確認。**PASS**。
- 外部UDP試験も維持（2試験ともPASS）。
- 実測: host/musl test ok（外部TCP+UDP統合2）、clippy/fmt clean、musl static-pie 7,122,048B sha256 27b0340b…6b79、no PT_INTERP/DT_NEEDED。
- **PENDING**: UDPフローテーブル、TCP Semaphore、JoinSet回収、双方向MRU、SSTP/PPP制御、認証試行制限、TLS世代分離、外部ICMP Echo、T07/T08/T09/T10（全条件充足時）。

### 4u. R07a Router/NAT境界・ACL安全性（2026-12-04）

- **IPv4検証の一元化**: `router.rs` の `route()` を唯一の IPv4 検証経路に。`serve.rs` の重複検証 `external_dst()` を廃止。全検査（長さ/checksum/frag/TTL/送信元詐称）を `route()` に集約。
- **3値分類**: `enum Route { Internal, External{dst,ipv4}, Dropped }`。`External` は**全検査通過後**のみ返す。virtual subnet 宛（未割当含む）・spoof・frag・TTL=1・checksum 不正・c2c無効は `Dropped`。`Router` に subnet を保持し in-subnet を内部判定。
- **不正パケットのNATフォールバック禁止**: `serve.rs` の `if route().is_err(){ external_dst... }` フォールバックを廃止。`Route::External` の時のみ `external_access && acl.is_external_allowed(dst)` を満たせば NAT へ inject。
- **external_access=false の適用**: `run_session` で `external_access` が false のとき `Usernet` を生成せず `nat=None`（外部OSソケット非生成）。
- **ACL特殊用途アドレス**: `acl.rs` を IANA 特殊用途の明示レンジに。`NEVER_RELAY_RANGES`（0.0.0.0/8, 192.0.0.0/24, TEST-NET, 6to4 relay, 198.18/15, 240/4）は allow_cidr でも**常に拒否**。`PRIVATE_RANGES`（10/8, 172.16/12, 192.168/16, 100.64/10）は明示 allow で許可。std の unstable API に依存しない。
- **試験**:
  - router 単体8件（`external_valid_destination_classified`, `invalid_external_packets_dropped_before_nat`=不正checksum/frag/TTL=1/長さ不一致/非IPv4で Dropped, 既存6件維持）。
  - acl 単体7件（`iana_special_purpose_denied`, `special_purpose_still_denied_even_if_allow_cidr_matches` 追加）。
  - 統合 `usernet_integration.rs` 4件: `denied_invalid_and_disabled_external_create_no_socket`（external_access=false/ACL拒否/不正checksum の3ケースでサーバ受信カウンタ=0）、`loopback_destination_creates_no_socket`（明示allowでもループバック非中継）。既存の外部TCP/UDP実通信2件は**回帰なしで維持**。
- 実測: host/musl `cargo test` ok（lib 94 + 統合 usernet 4 含む）、clippy -D warnings clean、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、sha256 d2091d9d…dedaf、phase0 11/11・phase1 3/3。
- **PENDING（R07a対象外）**: UDPフローテーブル、TCP Semaphore、JoinSet回収、双方向MRU、SSTP/PPP制御、認証試行制限、TLS世代分離、外部ICMP Echo、T09/T10。ループバック禁止の本番ACLを緩めない。

### 4v. R07b セッション終了処理・全子タスク所有権（2026-12-04）

- **SessionGate 共有終了状態**: `closing: Arc<AtomicBool>` を導入。`close()` を呼ぶと全 Clone で `network_ready()=false`。`with_closing()` でサーバの終了フラグと共有。Session ID/Reservation 有効性は維持。
- **Usernet 全タスク所有権**: トップ `JoinSet`（runner / stack入出力 / TCP・UDPマネージャ）＋各マネージャの `JoinSet`（TCP中継子 / UDP writer・フロー子）。`Usernet::shutdown(grace)` は `abort_all` 後 `join_next` で期限付き回収（無期限待機なし）。`Drop` は best-effort abort。netstack-smoltcp は内部タスクを spawn しない（Runner は Future、TCP/UDP は stack 駆動）ことを確認。
- **PPP writer**: `AbortOnDrop<JoinHandle>` で、セッション親タスクのキャンセル・panic 時も writer を abort（残存防止）。正常終了時は期限付き await 後、必要なら abort。
- **終了順序（run_session）**: ① `gate.close()` → ② `drop(reg)`（Router 登録解除・配送停止・router の tx 破棄）→ ③ `nat.shutdown(2s)`（NAT 全タスク・外部OSソケット回収）→ ④ writer を 2s 期限で停止・回収 → ⑤ `drop(reservation)`（仮想IP・session id 解放）。各段は有界。
- **サーバ側タスク管理**: `ServerShared`（Semaphore＋`HashMap<id,SessionEntry{handle,closing,notify}>`）＋`ServerHandle`。`run_on_managed` が accept ループを spawn して handle を返す。`ServerHandle::shutdown()` は `store.shutdown()`（reloader 停止）→ `shared.shutdown()`（各 session へ closing+notify、3s 期限で回収、残りは abort）→ accept/reloader を abort・await。`run`/`run_on` は `run_on_managed` の薄いラッパ。接続タスクは detach せず server が所有。
- **異常終了の伝播**: TLS EOF / CallDisconnect / CallAbort / write 失敗は read ループから Err/Ok で離脱→共通 teardown。サーバ終了は closing+notify で read ループを即離脱（`notify.notified()` を select）。個別フロー失敗（接続拒否等）はセッション全体を終了させない（`tcp_conn`/`udp_flow` の Err は握り潰し）。確立セッションにハンドシェイク期限を適用しない（期限は `connection` のみ）。
- **試験 `tests/session_teardown.rs`（5件, host/musl PASS）**: `tcp_open_then_disconnect_reclaims_all`（外部TCP保持→CallDisconnect→外部socket閉鎖 active=0→ランタイム生存→同一ユーザー再接続→server shutdown await）、`call_abort_reclaims_all`、`tls_eof_reclaims_all`、`udp_pending_then_disconnect_no_stale_reply`（応答待ち切断→新セッションが同一IP/同一5タプルで旧応答非混入）、`server_shutdown_reclaims_session`（セッション保持中の server 正常終了・回収・ランタイム生存）。共通ヘルパは `tests/common/mod.rs`。
- 実測: host/musl `cargo test` ok（lib 94 + session_teardown 5 + usernet 4 他）、clippy -D warnings clean、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、sha256 f078bada…7896、phase0 11/11・phase1 3/3。
- **PENDING（R07b対象外）**: TCP Semaphore（`max_tcp_per_client` は count のみ・非解放）、UDPフローテーブル、双方向MRU、SSTP/PPP制御、認証試行制限、TLS世代分離、外部ICMP Echo、T10。R07b の T09 は「全条件成立時 PASS」とし、TCP Semaphore/UDPフローテーブル導入後の再検証を残す。

### 4w. R07b2 終了管理の残存問題修正（2026-12-04）

- **サーバ側単一 Supervisor**: `ServerShared`（register/deregister 競合あり）を廃止し、`supervisor()` が 1 つの `JoinSet<u64>` で全接続タスクと per-session close シグナルを所有。accept・登録・ reap が同一タスク内のため登録競合なし。`try_join_next` で終了済みハンドルを逐次回収（蓄積防止）。停止は accept 停止→全 session へ closing+notify→`SHUTDOWN_GRACE` で `join_next` ドレイン（残りは abort）。stop 要求（watch `send(true)`）と停止完了（supervisor future 完了）を区別。
- **接続上限**: `try_acquire_owned` で非ブロッキング。満杯時は接続を拒否（drop）し、shutdown を妨げない。`ServerHandle` は `Option<JoinHandle>`＋`Drop` で最悪時 abort（detach 防止）。`shutdown()` は `SUPERVISOR_HARD` 期限で supervisor を await（超過時 abort）。`wait()` で supervisor のみ await。
- **NAT 協調停止**: `Usernet` は `watch` stop を全マネージャへ配布。runner/stack 入出力/TCP・UDP マネージャは stop を select で監視し、マネージャは停止時に自らの子 `JoinSet` を `abort_and_join`（abort 後 join_next で期限付き回収）してから return。`Usernet::shutdown` は stop 送信→マネージャ await（子をドレイン）→残り abort。停止要求と完了を区別し、期限超過タスクを「回収済み」と扱わない。
- **inject 非ブロッキング**: `Usernet::inject` を `try_send` 化。NAT キュー満杯でもセッション終了通知を処理可能。
- **writer 異常終了伝播**: `run_session` の select に writer 完了分岐を追加（writer 終了で reader 待ち解除）。write/flush に `WRITE_TIMEOUT`（10s）を適用。`AbortOnDrop` で親キャンセル/panic 時も writer abort。Gate 失効後は `network_ready()` で NAT inject を抑止。
- **試験 `tests/session_teardown.rs` 9件（host/musl PASS）**: 既存5＋`multiple_sessions_then_server_shutdown`, `shutdown_at_max_clients`, `new_connection_vs_shutdown_race`, `nat_stopped_no_new_external_socket`。`udp_pending_then_disconnect_no_stale_reply` で `ip_a==ip_b` を明示検証。`session.rs` に `gate_close_propagates_to_clones` 追加。ランタイム終了を証拠にしない（各試験で `tokio::spawn().await` により生存確認）。
- 実測: host/musl `cargo test` ok（lib 95 + session_teardown 9 + usernet 4 他）、clippy -D warnings clean、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、sha256 35fa7c06…3dbdc、phase0 11/11・phase1 3/3。
- **PENDING（次工程）**: TCP Semaphore（`max_tcp_per_client` を OwnedSemaphorePermit 化・解放）、UDP フローテーブル。T09 は部分PASS（タスク数直接計測・親単体キャンセル・ライタ停止の直接試験は未）。

### 4x. R07c TCP同時フロー制限・枠再利用（2026-12-04）

- **TCP Semaphore**: `usernet.rs` の単調増加 `count` を廃止。セッション単位 `Semaphore(max_tcp_per_client)` を `try_acquire_owned` で非ブロッキング取得し、`OwnedSemaphorePermit` を中継タスクが生存期間中保持。成功/失敗/異常/abort で RAII 自動解放。上限超過時は仮想 `TcpStream` を `drop`（待機タスク非生成）。ACL 維持。
- **tcp_conn**: 10s ハードコードを `limits.connect_timeout_sec` に。`copy_bidirectional` の `Err` を握り潰さず `Result` で返し呼び出し側で `debug` ログ（正常EOF/拒否/timeout/中継異常を区別）。個別フロー失敗でセッション全体は終了しない。
- **JoinSet 継続回収**: `pending` にステージ→ループ先頭で `spawn`。select は `tcp.next`/`children.join_next`（`if has_children` で空セット busy loop 回避）/`stop.changed`。完了タスクは回収され保持数が増えない。
- **停止整合**: stop 後は新規 `tcp.next`・spawn・OS 接続なし。既存子は `abort_and_join`、permit は RAII 解放。
- **writer 二重 await 修正**: select で writer 完了→`writer_finished=true`、teardown で再 poll しない。
- **試験 `tests/tcp_flow_limit.rs` 2件（host/musl PASS）**: `tcp_flow_limit_and_reuse`（max_tcp=2: 2本確立→3本目OS接続増えず→既存2本可→RST終了→新規確立→4回反復→Bob独立→SSTP切断でAlice回収, 実OSカウンタ）、`tcp_connect_refused_reuses_permit`。`setup_tcp`・`open_external_tcp_sport`・`tcp_pkt` に RST/FIN 追加。
- 実測: host/musl test ok（lib 95 + tcp_flow_limit 2 + session_teardown 9 + usernet 4 他）、clippy/fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、sha256 868e8637…df43、phase0 11/11・phase1 3/3。
- **PENDING（次工程）**: UDP フローテーブル、half-close・connect timeout 実証、未認証/キュー/認証試行制限、T09/T10 全条件。

### 4y. R07d UDPフローテーブル・ソケット再利用・idle回収（2026-12-04）

- **設計**: フロー毎に 1 つの OS UDP ソケット＋1 つの所有タスク（並行 recv なし＝過去の失敗構造を回避）。UDP Manager が (client src, external dst) をキーにフローを管理。フローは flow key・世代ID・有界送信キュー・connected ソケット・最終通信時刻・終了情報を持つ。同一フローへの新規データグラムは既存キューへ投入（データグラム毎のソケット/受信タスク非生成）。
- **フロータスク**: 単一タスクがソケットを所有し select で「クライアント送信/ソケット受信/idle/stop」を処理。複数応答・非1対1 UDP に対応。netstack 応答は `(payload, dst, src)` の成功実装と同一順序。受信バッファは mtu+1 で切り詰め検出、切り詰めは正常配送しない。
- **資源制限**: `max_udp_per_client` は同時フロー数上限（累積ではない）。超過は新規フローを拒否（待機タスク非生成）、既存フローは継続可。`udp_idle_timeout_sec` を適用、通信で `last` 更新、終了でテーブル削除・枠再利用。JoinSet 継続回収。世代IDで旧フロー終了が新同一キー・フローを誤削除しない。
- **安全性/終了**: OS ソケット作成前に ACL 検査。R07a 境界維持。stop 後は新規フロー禁止。UDP Manager・全フロー・writer を所有し SSTP 切断で `abort_and_join`。キュー満杯でも停止を妨げない（`try_send`）。TCP も pending→spawn 直前に stop 再確認。
- **試験 `tests/udp_flow_limit.rs` 5件（host/musl PASS）**: `udp_same_flow_socket_reuse`（同一フロー3データグラム→OS送信元port同一）、`udp_multiple_responses`（1要求→3応答）、`udp_independent_flows`（異なるclient sport→独立ソケット）、`udp_flow_limit_and_idle_reuse`（max_udp=2で3本目拒否・既存継続・idle回収・枠再利用）、`udp_alice_bob_same_port_isolated`（同一port混同なし・Alice切断でBob維持）。共通 `setup_udp(max_clients,max_udp,idle,...)`・`ipv4_udp_ext_sport`。
- 実測: host/musl test ok（lib 95 + udp_flow_limit 5 + tcp_flow_limit 2 + session_teardown 9 + usernet 4 他）、clippy/fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、sha256 b19c0349…e5da、phase0 11/11・phase1 3/3。
- **PENDING（次工程）**: TCP FIN/half-close・connect timeout 実証、全タスク終了の厳密検証、未認証/キュー/認証試行制限、外部ICMP、T09/T10 全条件。

### 4z. R08a TCP FIN/half-close・connect timeout・上限超過の完全ハンドシェイク（2026-12-04）

- **背景**: 第2セッションの TCP 試験は RST で接続枠再利用を実証し、FIN/half-close/connect timeout は PENDING だった。今回は試験クライアント側の seq/ack 管理を正しく行い、FIN の正常終了・half-close を本番中継経由で実証する。
- **試験クライアント**: `tests/tcp_close.rs` に状態を持つ scripted TCP クライアント `ScriptedTcp` を追加。自前で seq/ack を管理し、受信データ・FIN に ACK を返し、peer FIN に ACK して正常終了する。`connect()`（SYN/SYN-ACK/ACK）、`send()`（PSH|ACK・seq 進行）、`fin()`（FIN|ACK・1 消費）、`poll()`/`recv_data()`/`wait_fin()` を提供。netstack の API と Tokio の `copy_bidirectional` をそのまま利用し、TCP スタックの自作や upstream 改変は行わない。
- **本番中継側の確認**: `copy_bidirectional` が FIN/half-close を正しく伝播（client FIN→OS write shutdown→server EOF→OS read EOF→vstream FIN）することを、3試験で実証。変更不要。
- **試験（`tests/tcp_close.rs` 5件, host/musl PASS）**:
  - `client_half_close_graceful_fin_reuses_permit`: client FIN→server クローズ→client が server FIN 受信・ACK→permit 解放→新フロー完全ハンドシェイク（max_tcp=1）。
  - `external_os_half_close_then_client_fin`: server が write 側 half-close（FIN）→client 受信・ACK→client 継続送信（server 読取）→client FIN→正常クローズ。
  - `connect_timeout_releases_permit`: ブラックホール宛（同一サブネット未使用 IP・ACL 明示許可）で OS connect が 1s で timeout→permit 解放→実 echo へ新フロー（connect_timeout_sec=1）。
  - `limit_blocks_full_handshake_third_flow`: max_tcp=2 で3本目が **SYN-ACK への ACK まで完了**しても OS 接続非発生→既存フロー継続→graceful FIN で permit 解放→新規フロー完全ハンドシェイク。
  - `graceful_fin_isolated_and_reclaimed_on_disconnect`: Alice FIN→切断で Alice 回収、Bob のフロー維持・継続通信。
- **共通ヘルパ**: `tests/common/mod.rs` に `setup_tcp_timeout`（`limits.connect_timeout_sec` 上書き）を追加。
- 実測: host/musl `cargo test` ok（lib 95 + tcp_close 5 + tcp_flow_limit 2 + udp_flow_limit 5 + session_teardown 9 + usernet 4 他）、clippy -D warnings clean、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、sha256 b19c0349…e5da（ライブラリ無変更のため同一）、phase0 11/11・phase1 3/3。
- **PENDING（次工程）**: UDP payload 上限と MTU 整合、全タスク終了の厳密検証、未認証/キュー/認証試行制限、双方向/宛先 MRU、SSTP/PPP 制御、TLS 世代分離の完全版、外部ICMP、T09/T10 全条件。

### 4aa. R08b-1 双方向MRU・MTU・UDPパケット境界の整合（2026-12-04）

- **RFC/AGENTS確認**: RFC 1661(LCP MRU), RFC 1332/1877(IPCP), MS-SSTP §2.2.1(SSTP 4Bヘッダ+PPP), AGENTS §5.3/§6.2/§6.3。SSTP 12bit長さ上限4095 → IPv4実効上限 = 4095-4(SSTP)-2(PPP) = **4089** (`router::SSTP_MAX_IPV4`)。
- **双方向MRU管理**: `serve::ppp_negotiate` がクライアント LCP ConfigReq の MRU オプション(type 1)を解析し `peer_recv_mru`(既定1500, 上限4089)を算出。サーバ広告は `local_recv_mru = min(config mru, 4089)`。`MruSet{local_recv_mru, peer_recv_mru}` を gate/reservation と共に返す。設定値だけで全セッションの送受信上限を決めない。
- **Router**: セッション毎に `recv_mru`(=peer広告値)を保持。入方向は `local_recv_mru` で検証、転送先は `deliver()` で宛先 `recv_mru` を検証(超過は破棄)。自前フラグメント再構成なし。TTL/DF/frag/checksum は従来どおり破棄(ICMPエラー生成はv0.1対象外として記録)。
- **usernet/netstack MTU**: `spawn(local_recv_mru, peer_recv_mru)` で `mtu = min(local, peer, 4089)`。UDP payload上限 = `mtu - 20(IPv4) - 8(UDP)`。受信バッファ = payload上限+1 で切り詰め検出、超過応答は配送しない。netstack-smoltcp 0.2.5 の `max_transmission_unit`(Medium::Ip=IP MTU)を確認済。
- **UDP残課題**: idle期限延長を `udp_idle_extension` で独立試験(600ms間隔×3で同一OSソケット、1.3s空きで回収→新ソケット)。OSソケット生成直前に stop 再確認(bind前後)。キュー満杯は当該データグラムのみ破棄(フロー維持)を明示。
- **R08a証拠補強**: `external_os_half_close_then_client_fin` で FIN後にクライアントが送ったデータをサーバ側で assert。`connect_timeout_releases_permit` で別IPの probe により実timeoutを検証、拒否/timeoutを時刻で区別、再現不可なら BLOCKED 記録(非失敗)、permit leak は失敗。
- **試験**: router単体+3(`per_session_recv_mru_forward`, `local_recv_mru_inbound_boundary`, `sstp_max_ipv4_boundary`)。`tests/mru_mtu.rs` 6件(`udp_max_payload_boundary`, `udp_over_max_reply_not_truncated`, `udp_idle_extension`, `internal_forward_respects_dest_mru`, `external_reply_respects_client_mru`, `sstp_max_ipv4_roundtrip`)。共通 `handshake_with_mru`・`setup_mru_udp` 追加。
- 実測: host/musl `cargo test` ok（lib 98 + mru_mtu 6 + tcp_close 5 + 他）、clippy -D warnings clean、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,232,672 bytes sha256 90e82850…ef28、phase0 11/11・phase1 3/3。
- **PENDING（次工程 R08b-2）**: JoinSet異常終了・panic時のフロー情報回収、stack runner致命的異常のセッション伝播、強制終了時の全タスク回収の厳密検証、SSTP/PPP制御、認証試行制限、TLS世代分離の完全版、外部ICMP、T09/T10 全条件。

### 4ab. R08b-2 異常終了伝播・タスク所有権・資源回収（2026-12-04）

- **Supervisor 常時回収**: `supervisor()` の select に `join_next_with_id()`（`if !set.is_empty()` で busy loop 回避）を追加。正常終了は `Ok((task_id, session_id))` で meta を除去、panic/abort は `Err(JoinError)` の `id()` と `task_to_session: HashMap<Id,u64>` から SessionMeta を回収（リーク防止）。accept が来なくても完了タスクが残らない。
- **ServerHandle キャンセル安全**: `shutdown`/`wait` で take した `JoinHandle` を `AbortOnDrop` で包み、await 中に future が drop されても supervisor を abort（detach 防止）。`tests/teardown_cancel.rs` 2件で「shutdown/wait 途中キャンセル→listener 破棄→新規接続不可」を実証。
- **NAT 致命的異常の伝播**: `usernet::spawn` に `fatal: watch::Sender<bool>` を導入。runner / stack 入出力 bridge / TCP manager / UDP manager / UDP writer の予期せぬ終了を `spawn_base` が `Err(())` として集約し `fatal.send(true)`。`run_session` は `nat.fatal_receiver()` を select で監視し、発火で gate 閉鎖→Router 解除→NAT・writer 回収→IP 予約解放。他セッション・supervisor は継続。fault-injection（`--features fault-injection` の `SSTP_FAULT_KILL_RUNNER`）で runner 異常終了→該当セッションのみ終了を実証。
- **panic/abort 後の JoinSet メタ回収**: fault-injection（`SSTP_FAULT_PANIC_USER`）でユーザのセッションタスクを panic させ、supervisor が JoinError から SessionMeta を回収→サーバ継続→同一仮想IP再利用を実証（`tests/fault_injection.rs`）。
- **abort_and_join の成否区別**: 期限超過後は `false` を返し「回収未確認」を成功として報告しない。`Usernet::shutdown` は `bool` を返し、未確認時は debug ログ。子（grace 2s）と親（SESSION_TEARDOWN_GRACE 2s/supervisor 3s）の期限を整合。
- **UDP Full/Closed 区別**: 既存フローへの enqueue は `TrySendError::Full`＝当該データグラムのみ破棄（フロー維持）、`Closed`＝フロー終了（テーブル除去）。writer の `send` 失敗は `FlowEnd{fatal:true}` で manager に伝播。
- **MRU 検証**: クライアント LCP MRU オプション(type 1)の重複・長さ≠2・0 を拒否し、異常 MTU が stack へ渡らないようにする（LCP 全体の状態機械は R08c）。
- 実測: host/musl `cargo test` ok（lib 98 + teardown_cancel 2 + fault_injection 2(feature) + 他）、clippy -D warnings clean、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,244,992 bytes sha256 b9efdb08…4969、phase0 11/11・phase1 3/3。
- **PENDING（次工程 R08c）**: SSTP/PPP制御（Echo/Disconnect/Abort/LCP Terminate）、認証試行制限、TLS世代分離の完全版、外部ICMP、T09 のタスク数直接計測・ライタ書込停止の直接試験、T10 全条件。

### 4ac. R08b-2a 異常終了処理の独立レビュー反映（2026-12-04）

- **UDP writer 異常終了の即時伝播**: `udp_relay` の writer_fatal 検出（try_join_next_with_id / join_next_with_id 双方）で `fatal=true` に留めず `break 'relay` で即座にループを抜け、新規フロー処理を止めて子回収とセッション通知へ。
- **UDP JoinError 回収**: `task_to_flow: HashMap<tokio::task::Id,(FlowKey,u64)>` を導入。正常 `Ok((id,end))`・panic/abort `Err(JoinError).id()` いずれでも世代チェック付きで FlowEntry を retire。writer の panic は `writer_id` 一致で基盤異常（fatal）、個別フローの panic は当該フローのみ終了（枠再利用）。旧世代の完了で新世代を削除しない。
- **NAT 基盤タスクの panic 伝播**: `spawn_base` を `AssertUnwindSafe(fut).catch_unwind()` で包み、`Ok(Ok(()))`＝通常停止のみ非 fatal、`Ok(Err(()))`＝異常終了・`Err(_)`＝panic を fatal 通知。runner/入出力bridge/TCP・UDP manager/UDP writer を対象。
- **UDP 応答キュー**: `udp_flow_task` の `wtx.try_send` を Full＝当該データグラム破棄（フロー維持）/Closed＝フロー終了に区別（送信側キューに加え応答側も）。
- **終了結果の正確な集約**: `abort_and_join` は全子タスク回収確認時のみ `true`（期限超過は `false`）。`Usernet::shutdown` は `shutdown_result: Option<bool>` で初回結果を保持し再呼び出し時に同一結果を返す（未確認を成功で上書きしない）。子（2s）と親（2s/3s）の期限整合。
- **試験（fault-injection 6件, host/musl PASS）**: `udp_flow_panic_reuses_slot_and_bob_continues`, `udp_writer_panic_closes_only_that_session`, `base_panic_closes_only_that_session`, `udp_response_full_keeps_flow`, `panic_user_is_reaped_and_server_survives`, `runner_death_closes_only_that_session`。teardown_cancel 2件・既存全回帰維持。
- 実測: host/musl `cargo test` ok（lib 98 + fault_injection 6(feature) + teardown_cancel 2 + 他）、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,257,280 bytes sha256 1802508f…0a03、phase0 11/11・phase1 3/3。
- **PENDING（次工程 R08c）**: SSTP/PPP制御、認証試行制限、TLS世代分離の完全版、外部ICMP、T09 のタスク数直接計測・ライタ書込停止の直接試験、T10 全条件。

### 4ad. R08c-1 SSTP/PPP 状態機械と制御メッセージ（2026-12-04）

- **RFC/AGENTS確認**: MS-SSTP §2.2.2/2.2.8/2.2.13〜2.2.17（Control Packet・Status Info・Call Abort/Disconnect/Ack/Echo）、§3.1.1.1（Abort/Disconnect 状態機械）、§3.3.1.1（サーバ Call Establishment）、§3.1.5.1（不正メッセージ処理＝Call Abort）、RFC 1661（LCP §5 状態機械・Magic Number・Protocol/Code-Reject）、RFC 1332/1877（IPCP）。
- **SSTP 状態機械（`serve::run_session`）**: 確立後の制御メッセージを規格どおり処理。Echo Request→Echo Response（属性なし）、Call Disconnect→Call Disconnect Ack 送信後クローズ、Call Abort→クローズ、Call Connected/Connect Request/Ack/Nak/Disconnect Ack 等の状態違反→Call Abort（Status Info=UNACCEPTED_FRAME_RECEIVED）送信後クローズ（fail-closed）。Call Connected 重複も状態違反として Abort。`sstp::validate_message` を全メッセージ種別に厳格化（Echo/DisconnectAck は属性 0、Abort/Disconnect は Status Info のみ 0/1）。
- **SSTP キープアライブ（Hello Timer）**: `limits.sstp_hello_interval_sec`（既定 60、0 で無効）後に Echo Request を送信、応答が `limits.sstp_echo_timeout_sec`（既定 30）以内に無ければクローズ。設定は `[limits]` に追加（AGENTS §7.1 の暫定スキーマの範囲内、既定値は後方互換）。
- **PPP LCP 状態機械（`serve::lcp_negotiate`）**: サーバ ConfigReq に MRU・Auth-Protocol(MS-CHAPv2)・Magic Number を広告。クライアント ConfigReq は全オプション検査のうえ Ack（未対応オプションは Configure-Reject、非 MS-CHAPv2 認証は Configure-Nak、0/重複 MRU も Reject/Nak）。自 ConfigReq は Ack 内容一致で成立、Nak/Reject は有限再送（`MAX_CONF_RETRY=8`）または AuthProto 拒否で失敗。Terminate→Terminate Ack＋失敗、Echo→Echo Reply、Code/Protocol-Reject は失敗、Magic Number ループ検出、未知 LCP コードは Code-Reject。
- **PPP 非対応プロトコル**: CCP(0x80FD)・IPv6CP(0x8057) を LCP Protocol-Reject で拒否（交渉中・確立後とも）。確立後に IPv4(0x0021) 以外で未知プロトコルが来たらクローズ。
- **PPP IPCP（`serve::ipcp_negotiate`）**: 双方 Configure、DNS 種別未設定は Reject・値誤り/0 は Nak、予約 IP 一致で Ack、Terminate→Terminate Ack＋失敗、Code-Reject 失敗。
- **データパス安全性**: `network_ready` の論理積を維持。確立後の再交渉（LCP ConfigReq）・Terminate・未知プロトコル・状態違反で即座にデータパスを閉じる（`gate.close()`→Router 解除→NAT/writer 回収→IP 予約解放の既存 teardown）。認証前・IPCP 成立前の IPv4 はネゴシエーションループで無視され転送されない。
- **構造変更**: `run_session` のライタ入力を「完全な SSTP フレーム」に変更し、Router/NAT からの PPP フレームを run_session 経由で build_data して制御フレームと一本化（単一ライタで順序保証）。`usernet::spawn`/`router.register` への `tx` は PPP フレーム通道のまま。
- **試験 `tests/sstp_ppp_control.rs` 20件（host/musl PASS）**: `sstp_echo_request_is_answered`, `sstp_call_disconnect_is_acked_and_closes`, `sstp_call_abort_closes`, `sstp_unexpected_control_triggers_abort`, `sstp_duplicate_call_connected_triggers_abort`, `sstp_keepalive_sends_echo_and_detects_timeout`, `lcp_echo_request_is_answered_after_open`, `lcp_terminate_is_acked_and_closes`, `lcp_renegotiation_closes_data_path`, `ccp_and_ipv6cp_are_protocol_rejected_and_session_survives`, `lcp_unsupported_option_is_rejected`, `lcp_wrong_auth_protocol_is_nakd`, `lcp_terminate_during_negotiation_is_acked`, `lcp_echo_during_negotiation_is_answered`, `lcp_wrong_identifier_is_ignored_then_correct_ack_opens`, `lcp_duplicate_config_req_is_idempotently_acked`, `lcp_auth_protocol_reject_fails_negotiation`, `ipv4_before_ipcp_is_not_forwarded_but_after_is`, `data_frame_with_bogus_protocol_closes`, `data_path_closed_on_disconnect_releases_ip_for_reuse`。sstp 単体に属性規則・Status Info レイアウト試験を追加。共通ヘルパ `connect`/`finish_handshake`/`send_ctrl`/`try_read_raw`/`try_read_ctrl`/`try_read_ppp`/`setup_hello` を `tests/common/mod.rs` に追加。
- 実測: host `cargo test` ok（lib 101 + sstp_ppp_control 20 + 他）、musl `cargo test` ok、clippy -D warnings clean（default）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,285,952 bytes sha256 8cb1b80b…ef6、phase0 11/11・phase1 3/3、fault-injection 6件 PASS。
- **PENDING（次工程 R08c-2）**: 認証試行制限・未認証接続数制限、TLS 世代分離の完全版（接続毎期限評価・再開分離）、T09 のタスク数直接計測・ライタ書込停止の直接試験、T10 全条件、Windows 実機相互運用（BLOCKED）。

### 4ae. R08c-1a SSTP/PPP 状態機械の独立レビュー反映（2026-12-05）

- **RFC/AGENTS確認**: RFC 1661 §5.8（Echo の Magic-Number は 4 octets、LCP Opened 以外では受信 Echo を silently discard）、§6.4（Magic-Number 衝突時は異なる値の Configure-Nak、Nak 受信時は新 Magic-Number で新 ConfigReq）、§4.6（Restart Timer 既定 3s、Max-Configure 既定 10）、RFC 1332/1877（IPCP Nak/Reject/再送）、MS-SSTP §2.2.8/§2.2.10/§2.2.13〜2.2.17（Status Info レイアウト・Status 値、Call Connect Nak の Status Info 必須）。
- **LCP Echo/Magic-Number（`serve::lcp_negotiate`/`run_session`）**: Echo の Data を `Magic-Number(4)+Data` として解析（4B未満は silently discard）。Echo Reply は Identifier を複製し Magic-Number に自前値、Data は元 Data。LCP Opened 以前の Echo は silently discard。`our_magic`/`peer_magic` を `MruSet` に保持し確立後も Echo Reply に使用。Magic-Number 衝突時は異なる新 Magic-Number を提示する Configure-Nak を送り返信し、以後の ConfigReq に新値を使用。
- **LCP/IPCP 状態遷移**: Configure-Nak は提示値（MRU）を採用、Configure-Reject は拒否オプションを除去して再送（Auth-Protocol/IP-Address の Reject は失敗）。内容変更時は Identifier を更新し、古い Identifier/Ack は成立に使わない。Restart Timer（`limits.lcp_restart_interval_sec` 既定 3、1..=60）で無応答 ConfigReq を `limits.max_configure_retries`（既定 10、1..=20）まで再送し、超過で失敗。IPCP も同様。
- **SSTP 制御属性**: `sstp::validate_message` を全メッセージ種別に厳格化（重複属性拒否、Echo/DisconnectAck は属性 0、Abort/Disconnect は Status Info のみ・AttribValue 禁止、CallConnectRequest は Protocol ID 必須＋Status Info 許容、Ack は 36B Crypto Binding Req、CallConnected は 100B Crypto Binding、Nak は Status Info）。Call Connect Nak に Status Info を付与。Status 値定数（DUPLICATE/UNRECOGNIZED/INVALID_LENGTH/REQUIRED_MISSING/STATUS_INFO_NOT_SUPPORTED 等）を追加。`run_session` で受信制御に `validate_message` を適用し、不正時は Call Abort（ATTRIB_NOT_SUPPORTED_IN_MSG）で fail-closed。
- **単一ライタと停止安全性**: `out_tx.send().await` を全て `try_send` に変更し、キュー満杯は `break Err` で即時 teardown（停止/NAT fatal/writer 検知を妨げない）。終了制御フレームは best-effort `try_send` 後 break、通常データは継続。ハンドシェイクの全 write/flush に `WRITE_TIMEOUT` を適用。既存の終了順序・資源管理は維持。
- **試験 `tests/sstp_ppp_control.rs` 26件（host/musl PASS）**: 既存20＋`lcp_echo_with_bad_magic_length_is_discarded`, `lcp_echo_before_open_is_discarded`, `lcp_magic_collision_is_nakd_with_new_magic`, `lcp_reject_optional_mru_is_removed_and_resent`, `lcp_restart_timer_retransmits_then_expires`, `sstp_invalid_attribute_triggers_abort_with_status_info`, `queue_full_does_not_block_shutdown`（3B/空 Echo の旧試験を 4B Magic-Number に修正）。sstp 単体に Status Info 解析・AttribValue 禁止・重複属性・CallConnectRequest Status Info・Crypto Binding 長さ試験を追加。共通 `setup_restart` を追加。
- 実測: host `cargo test` ok（lib 106 + sstp_ppp_control 26 + 他）、musl `cargo test` ok、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,310,528 bytes sha256 4b0c8cb3…171d、phase0 11/11・phase1 3/3、fault-injection 6件 PASS。
- **PENDING（次工程 R08c-2）**: 認証試行制限・未認証接続数制限、TLS 世代分離の完全版、T09 のタスク数直接計測・ライタ書込停止の直接試験、T10 全条件、Windows 実機相互運用（BLOCKED）。

### 4af. R08c-1b PPP 交渉状態と交渉結果の整合（2026-12-05）

- **RFC/AGENTS確認**: RFC 1661 §5/§6.4（Configure 状態機械・Magic-Number・再交渉）、RFC 1332/1877（IPCP）、AGENTS §5.4（network_ready の論理積）。
- **LCP/IPCP 状態管理**: 不適切な新規 Configure-Request 受信時は相手側の成立状態（client_confirmed）を失効。Nak/Reject 再交渉時は自分側の成立状態（server_confirmed）を失効。成立は最後に送信したオプションと Identifier の Ack のみ（古い Identifier/Ack は無視）。CHAP 中の LCP 再交渉は `read_proto` で検知して fail-closed、IPCP 中の LCP 再交渉は `ipcp_negotiate` で検知して fail-closed、Crypto Binding 中は Data フレームを `read_control` が拒否。古い成立状態でデータパスを開かない。
- **交渉済みオプションの管理**: 初期既定値・提示中オプション（`our_opts`・永続・可変）・確定値（Ack 済み）を区別。Nak/Reject は提示中オプションを基準に処理。Reject されたオプションは `opt_remove` で除外し復活させない。Reject 内容が実際に送信したオプションと一致するか検証（不一致はエラー）。確定した `peer_recv_mru` を Router/NAT に反映。MRU 未交渉時は 1500、Magic 未交渉時は 0（`Option<u32>`=None）。Magic 衝突時の Nak 提示値（新値）と自分側の値を混同しない。Magic-Number の Nak は新乱数を採用（相手の提示値は採用しない）、Reject は専用パスで処理（`magic_nak` は Nak のみ）。
- **IPCP 方向の修正**: サーバー自身の ConfigReq に対する IP-Address Nak を、クライアント割当 IP ではなく設定済みサーバー IP（仮想ルーターアドレス）と比較。クライアントによるサーバー IP の任意変更は拒否。IP/DNS の重複オプションはパーサで拒否。
- **試験 `tests/sstp_ppp_control.rs` 35件（host/musl PASS）**: 既存26＋`lcp_bad_request_after_ack_invalidates`, `lcp_old_ack_after_nak_ignored`, `lcp_reject_does_not_resurrect`, `negotiated_mru_reflected_to_router`, `lcp_magic_nak_then_echo`, `ipcp_nak_server_ip_fails`, `lcp_renegotiation_blocks_ipv4`, `lcp_renegotiation_during_chap_fails`, `lcp_renegotiation_during_ipcp_fails`。Restart Timer 試験で `read_raw_status::Closed` を assert、キュー満杯試験で shutdown の期限内完了を assert。共通 `lcp_handshake`/`auth_and_call_connected`/`complete_after_lcp`/`read_raw_status` を追加。
- 実測: host `cargo test` ok（lib 106 + sstp_ppp_control 35 + 他）、musl `cargo test` ok、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,310,528 bytes sha256 26e3625c…04fd、phase0 11/11・phase1 3/3、fault-injection 6件 PASS。
- **PENDING（次工程 R08c-2）**: 認証試行制限・未認証接続数制限、TLS 世代分離の完全版、T09 のタスク数直接計測・ライタ書込停止の直接試験、T10 全条件、Windows 実機相互運用（BLOCKED）。

### 4ag. R08c-2 認証試行制限・未認証接続数制限・TLS 世代管理（2026-12-05）

- **RFC/AGENTS確認**: AGENTS §8.1（認証試行制限・有限上限）、§5.1.1（TLS ホットリロード）、§5.4（network_ready）、MS-SSTP §3.1.5.1、RFC 1661 §5/§6.4、RFC 2759（MS-CHAPv2 Failure）。
- **§0 PPP 残修正**: 確定した自分側 MRU（Ack 済み `our_opts` の MRU、未交渉時 1500）を `LcpNegotiated.local_recv_mru` 経由で `MruSet` に反映し Router/NAT のセッション別受信制限に使用。Nak は提示中オプションのうち不正 MRU（0/長さ≠2）を非採用、非 MS-CHAPv2 の Authentication-Protocol はエラー。Magic Number Reject 後は確定値 0（削除済みオプションを復活させない）。Reject は型・値・順序とも送信済みオプションと一致するか検証（不一致はエラー）。回帰試験 `lcp_nak_invalid_mru_not_adopted`, `lcp_nak_non_mschapv2_auth_fails`, `lcp_reject_value_mismatch_fails`, `lcp_nak_mru_reflected_in_confirmed_local_mru`, `lcp_magic_reject_then_echo_uses_zero` を追加。
- **未認証接続数制限**: `server.max_unauthenticated`（既定 32、1..=4096）を `max_clients` とは別に非ブロッキング取得（`try_acquire_owned`）。TLS/HTTP/SSTP/PPP 認証中の接続を制限。認証+CB+IPCP 成立（`ppp_negotiate` 成功）で `OwnedSemaphorePermit` を drop（解放）。TLS 失敗/認証失敗/timeout/切断/panic/abort は RAII で回収。ハンドシェイク全体に絶対期限（`handle_connection` で `connection` を `timeout_at(deadline, ...)` で包み、個別 write timeout の積み重ねで期限を超えない）。既存認証済みセッションは未認証枠に依存しない。
- **認証試行制限（`src/auth_limit.rs`）**: `AuthLimiter`（`Arc`）がユーザー単位・全体の失敗上限と一時ロックアウトを単調時計（`Instant`）で管理。`try_begin` が 1 ロックで per-user/global の pending 枠を原子的に予約（並列でも上限超過しない）。`AttemptGuard` が成功でユーザー失敗をクリア、失敗で加算しロックアウト設定、drop で pending 解放。未登録ユーザーも同一 Failure（E=691 R=1）で列挙を抑制。テーブルは `auth.max_tracked_users`（既定 1024）で上限（超過時は fail-closed）。`auth.max_attempts`（既定 5）・`auth.lockout_sec`（既定 300）・`auth.global_max_attempts`（既定 1000）。MS-CHAPv2 Failure を `build_chap_failure`（E=691、ロックアウト時 R=0、通常 R=1）で送信。秘密はログ非出力。設定は `init`/`check-config`/`serve` で共通（serde 既定＋範囲検証）。
- **TLS 世代管理（既存 `TlsStore`/`TlsGeneration` を活用、新規基盤なし）**: 接続毎に不変の TLS 世代を取得し Crypto Binding は同じ世代の `leaf_der` と束縛。新規 TLS 接続時に `is_valid_at` で有効期間確認（期限切れは新規拒否、既存維持）。有効な cert+key の組のみ原子的に採用（`RwLock<Arc<TlsGeneration>>`）。欠損/不正 PEM/鍵不一致/名前不一致/期限切れ/書換え途中は旧世代維持。セッション再開無効（`NoServerSessionStorage`）・0-RTT 無効（`max_early_data_size=0`）で世代跨ぎ再開を禁止。reload 監視の停止（`shutdown`）、失敗ログのレート制限、回復通知（`recovered`）、世代番号・公開証明書 fingerprint・有効期限のログを追加。秘密鍵の内容はログ非出力。
- **試験**: `tests/ratelimit.rs` 9件（`unauth_limit_rejects_excess_and_reuses_slot`, `unauth_slot_released_after_full_handshake`, `existing_session_continues_while_unauth_held`, `handshake_uses_absolute_deadline`, `per_user_lockout_after_repeated_failures`, `lockout_expires_and_auth_resumes`, `unknown_user_failure_is_uniform`, `global_limit_rejects_after_failures`, `bounded_table_rejects_unknown_when_full`）。`tests/tls_generation.rs` 2件（`tls_generation_a_to_b_live`, `invalid_reload_keeps_old_generation`）。`auth_limit` 単体5件。sstp_ppp_control 40件（§0 回帰含む）。
- 実測: host `cargo test` ok（lib 111 + ratelimit 9 + tls_generation 2 + sstp_ppp_control 40 + 他）、musl `cargo test` ok、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,335,136 bytes sha256 bb88cab8…f2c、phase0 11/11・phase1 3/3、fault-injection 6件 PASS。
- **PENDING（次工程 R08d/Phase5）**: 外部 ICMP Echo（R08d）、Phase 5 独立SSTPクライアント接続試験、T09 のタスク数直接計測・ライタ書込停止の直接試験、Windows 実機相互運用（BLOCKED）。

### 4ah. R08c-2a 接続寿命・認証制限の独立レビュー反映（2026-12-05）

- **RFC/AGENTS確認**: AGENTS §5.4（network_ready）、§8.1（認証試行制限・有限上限）、RFC 1661 §5/§6.4、RFC 2759（MS-CHAPv2 Failure R ビット）。
- **§1 ハンドシェイク期限の適用範囲（最優先）**: `handle_connection` の `timeout_at(deadline, connection(...))` が `connection` 末尾の `run_session` まで包み、確立済みVPN接続を既定30秒で強制終了していた。`connection` を `EstablishedSession` を返すハンドシェイク処理に変更し、`handle_connection` は `timeout_at(deadline, connection(...))` 成功後のみ `established.run()`（=run_session）を期限なしで実行。TLS/HTTP/SSTP/PPP/認証/CB/IPCP に絶対期限、run_session に期限なし。未認証枠の解放（`ppp_negotiate` 成功後 drop）と全接続枠の保持を維持。timeout 時は connection future の drop で `unauth_permit` が RAII 回収。
- **§2 AuthLimiter 修正**: ユーザー別上限を `failures + pending` で判定。成功時は pending>0 のエントリーを削除せず failures をリセット（pending==0 の時のみ削除）。pending>0 のエントリーは不削除。`try_begin` 冒頭で非稼働・期限切れエントリーを sweep 回収（bounded table が未登録ユーザーで恒久占有されない）。全体上限は `global_window` 期限で回復。未登録・無効ユーザーと誤パスワードの処理時間差を、dummy NT ハッシュで verify_nt_response を実行して抑制。CHAP Failure の R ビットは実際の終了動作と整合（誤パスワード/未登録=R=1 再試行可、ロックアウト=R=0）。
- **§3 MRU の残修正**: `Router` は従来 `self.local_recv_mru`（全体設定）で inbound を検証していた。`Endpoint` に `inbound_mru`（サーバー確定の per-session 受信 MRU）を追加し、`route()` は送信元セッションの `inbound_mru` で検証。`register(sid, ip, recv_mru, inbound_mru, tx)` に拡張し `run_session` は `mru.local_recv_mru` を渡す。設定上限・SSTP 容量（`SSTP_MAX_IPV4`）・MTU と矛盾しない。
- **§4 TLS 試験補強**: `tests/tls_generation.rs` を強化。A→B live（旧A継続・新規B CB成功）、stale CB（A ハッシュ）は `call_connected_status` で `ReadStatus::Closed`（実クローズ）を確認し panic/timeout を成功扱いしない。`invalid_reload_keeps_old_then_recovers`（不正鍵で旧世代維持→有効Bで回復）。`established_session_survives_past_default_handshake_deadline`（既定30秒を超え35秒 LCP Echo 継続）。
- **試験**: `tests/mru_session.rs` 1件（`server_side_nak_mru_is_applied_to_inbound`：サーバー側 MRU を 200 に Nak→250B inbound 破棄・150B 配送）。`tests/ratelimit.rs` 10件（`unauth_slot_released_on_handshake_timeout` 追加）。`tests/tls_generation.rs` 3件。`auth_limit` 単体9件（`per_user_limit_counts_pending`, `success_with_pending_keeps_entry`, `lockout_reclaimed_after_expiry`, `global_window_recovers` 追加）。`sstp_ppp_control.rs` 40件。
- 実測: host `cargo test` ok（lib 115 + ratelimit 10 + tls_generation 3 + mru_session 1 + sstp_ppp_control 40 + 他）、musl `cargo test` ok、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,343,360 bytes sha256 16bea9a5…fdbf（R08c-2a-1）、phase0 11/11・phase1 3/3、fault-injection 6件 PASS。
- **PENDING（次工程 Phase5/R08d）**: Phase 5 独立SSTPクライアント接続試験、R08d 外部ICMP、T09 のタスク数直接計測・ライタ書込停止の直接試験、Windows 実機相互運用（BLOCKED）。

### 4ai. Phase 5a 独立SSTPクライアント相互運用試験（2026-12-05, BLOCKED）

- **目的**: 独立クライアント（sstpc + pppd）による実接続で TLS 検証・SSTP・LCP・MS-CHAPv2・Crypto Binding・IPCP・IPv4 割当・ping を段階的に実証。
- **環境（実測）**: 非特権 uid=1001、CapEff=0、sudo 不可。`sstpc` 未インストール（Debian 候補 1.0.20）。`pppd` は setuid root・group `dip`（本ユーザー非所属 → 実行不可）。ppp カーネルモジュール無し、`/dev/ppp`・`/dev/net/tun` 無し。gcc/make あり。
- **upstream 確認**: sstpc は pppd を必須とし、MPPE 鍵は pppd→sstpc コールバックで渡る（MPPE 非交渉時は 0 埋め）。MS-CHAPv2 対応。証明書はシステム CA ストア（試験 CA 信頼に root）。
- **結果**: 独立クライアント実接続は **BLOCKED**。`docs/PHASE5.md` に再現コマンド（root: apt install sstp-client ppp・modprobe ppp・CA 信頼登録・peers 設定・sstpc 起動）と段階別 PASS/FAIL/BLOCKED 表を記録。ホストのネットワーク設定・デフォルトルート・本番VPNは不変更。独立クライアントのソース改変なし。
- **代替検証**: `tests/serve_handshake.rs`（固定バイト列の独立 SSTP wire 検証）と全自動試験は PASS だが、独立クライアント実接続の代替とはしない。
- **次**: Phase 5（root での sstpc 実接続・Windows 実機）先行、その後 R08d。

### 4aj. R08d 外部ICMP Echo 実装と安全な縮退（2026-12-05）

- **RFC/AGENTS確認**: AGENTS §6.4、RFC 792（ICMPv4 Echo Request/Reply）、Linux ping_group_range（非特権 Ping Socket）。
- **実装（`src/usernet.rs`）**: セッション単位の外部 ICMP Echo 中継。`socket(AF_INET, SOCK_DGRAM, IPPROTO_ICMPV4)` を socket2 で生成し `tokio::net::UdpSocket::from_std` で非同期送受信。方式は「未完了 Echo 要求ごとに 1 つの接続済み Ping Socket＋有限同時要求数」（AGENTS 第一候補）。外部へは ident=0（kernel 再割当）・seq=要求毎割当で送信し、受信 Echo Reply を source（接続済みソケット）・type 0・code 0・seq・payload で照合。実応答があった場合のみ、元の ident/seq/payload を保ち src=外部 dst・dst=クライアント IP の IPv4 Echo Reply を生成して返す（擬似成功は禁止）。
- **Router/ACL 連携**: `serve::run_session` で `Route::External` かつ ICMP Echo Request の場合、`nat.icmp_enabled()` なら `inject_icmp_echo` へ（TCP/UDP NAT には渡さない）。Router の IPv4 検証・送信元詐称防止・ACL（`acl.is_external_allowed`）を通過した要求のみ。ソケット生成前に宛先・Type/Code・チェックサム・サイズ・レート・同時上限を確認。
- **モード（`resolve_icmp_echo`）**: `auto`=起動時 probe し利用不可なら警告＋無効化、`enabled`=不可なら起動エラー、`disabled`=probe せず無効、`external_access=false`=モードに関わらず無効。probe は `Socket::new` のみ（sysctl 変更・raw socket・権限昇格なし）。TCP/UDP NAT・内部 ping には影響しない。
- **資源管理**: セッション `Semaphore(max_icmp_pending_per_client)` で同時要求上限、`icmp_echo_rate_per_client`（1 秒窓）でレート制限、`icmp_echo_timeout_sec` で有限待機。要求タスクは timeout で自己終了、セッション停止時は `abort_and_join`。既存の `Usernet` 所有・停止構造に統合（新デーモン・特権ヘルパーなし）。全体上限はセッション数×セッション上限で有限。
- **試験**: `tests/icmp_echo.rs` 5件（`auto_mode_external_icmp_no_pseudo_reply_session_alive`, `disabled_mode_no_icmp_and_session_alive`, `enabled_mode_errors_without_ping_socket`, `external_access_false_starts_without_ping`, `bad_checksum_external_icmp_no_reply`）。`usernet` 単体4件（`parse_icmp_echo_request_roundtrip`, `parse_icmp_echo_request_rejects_non_echo`, `build_icmp_reply_ipv4_layout`, `acl_blocks_loopback`）。
- **BLOCKED**: 本環境は Ping Socket 不可（`ping_group_range` 空）のため、実外部 Echo Reply の取得（T13/T17 の許可側）は BLOCKED。モック試験と実 OS ソケット試験を区別。実応答が無い場合は成功応答を返さないことを確認。
- 実測: host `cargo test` ok（lib 119 + icmp_echo 5 + 他）、musl `cargo test` ok、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,396,672 bytes sha256 f9fa9130…18c、phase0 11/11・phase1 3/3、fault-injection 6件 PASS。
- **PENDING**: Phase 5/6（独立クライアント・Windows 実機, BLOCKED）、T13/T17 実疎通、T09 のタスク数直接計測・ライタ書込停止の直接試験。

### 4ak. R08d-1 外部ICMP Echo 独立レビュー反映（2026-12-05）

- **RFC/AGENTS確認**: RFC 792（ICMPv4 Echo/Reply・チェックサム）、RFC 1661 §4.6、AGENTS §6.4、Linux ping socket（kernel が Identifier 再割当・受信時 ICMP チェックサム検証）。
- **ICMP 検証（`serve::parse_icmp_echo_request`）**: ICMP チェックサム（`verify_checksum`）を必須検証。非 ICMP・非 Echo・code≠0・不正長・不正チェックサムは `None`。`is_icmpv4_packet` で ICMP 判定し、`run_session` の `Route::External` で ICMP は専用経路（Echo Request は中継、それ以外/不正 ICMP は破棄）とし、**TCP/UDP NAT へフォールスルーさせない**。内部ルーター宛て Echo（dst=server_ip, code 0）は Router がローカル応答。
- **応答照合と MRU**: 外部 Sequence は中継が要求毎に採番（`next_ext_seq`、VPN 側 seq と区別）。受信 Reply は接続済みソケット（送信元フィルタ）＋`verify_icmp_reply`（type 0・code 0・seq=ext_seq・payload 一致）で照合。Identifier は Reply の ICMP ヘッダから取得（kernel 割当）。チェックサムは kernel が受信時検証（送信要求側は自前検証）。ICMP Reply 生成時は `max_reply=min(peer_recv_mru, SSTP_MAX_IPV4)` を適用。実応答なしの擬似成功は禁止。
- **要求寿命と停止**: 受理時（relay 受信時）に絶対期限 `deadline=now+timeout` を設定し、送信・受信とも `timeout_at(deadline,...)` で期限超過しない。PPP 応答キューは `try_send`（満杯時は非ブロッキング破棄）。ソケット生成前・配送前に stop 確認。正常応答・期限切れ・切断・キャンセルでタスク終了（`abort_and_join`）。既存 `Usernet` 所有構造を維持。
- **起動時資源管理**: `resolve_icmp_echo` を TLS リロード監視タスクの起動前に実行（`enabled` 起動失敗時に監視タスク・probe ソケットを残さない）。設定に有限範囲検証（`max_icmp_pending_per_client<=1024`、`icmp_echo_rate_per_client 1..=1000`、`icmp_echo_timeout_sec 1..=60`）。
- **試験**: `usernet` 単体8件（`parse_icmp_echo_request_rejects_bad_checksum`, `parse_icmp_echo_request_rejects_reply_type`, `verify_icmp_reply_matching`, `build_icmp_reply_ipv4_size_and_cap`, `parse_icmp_echo_request_roundtrip`, `parse_icmp_echo_request_rejects_non_echo`, `build_icmp_reply_ipv4_layout`, `acl_blocks_loopback`）。`tests/icmp_echo.rs` 6件（auto/disabled/enabled/external_access=false/bad checksum/internal router ping）。auto 試験は Ping Socket 利用可能環境で誤失敗しないよう probe 分岐。実 Ping Socket 応答の照合・レート/同時/timeout/queue/stop は純粋検証関数＋構造で担保（実 NIC は BLOCKED）。
- 実測: host `cargo test` ok（lib 119 + icmp_echo 6 + 他）、musl `cargo test` ok、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,400,768 bytes sha256 6c663a90…455、phase0 11/11・phase1 3/3、fault-injection 6件 PASS。
- **PENDING/BLOCKED**: T13/T17 実外部疎通（Ping Socket 不可）、Phase 5/6（独立クライアント・Windows 実機）、T09 のタスク数直接計測・ライタ書込停止の直接試験。


### 4al. R08d-1a ICMP 検証の残修正（2026-12-05）

- **Router ローカル Echo の Code 確認**: 内部ルーター宛て Echo Request で `msg_code==0` を必須化（`router.rs`）。code≠0 は破棄（`router_local_icmp_echo_bad_code_dropped`）。
- **レート制限の純粋関数化**: `rate_allow(recent, now, rate)` を抽出し relay が使用。1 秒窓で `rate` 超過を破棄、窓経過で再開（`rate_allow_limits_per_window`）。
- 既存の R08d-1 修正（ICMP チェックサム検証・専用経路・外部 seq・`verify_icmp_reply`・絶対期限・try_send・起動前 resolve・範囲検証）は維持。
- 実測: host `cargo test` ok（lib 121 + icmp_echo 6 + 他）、musl `cargo test` ok、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,400,768 bytes sha256 9be5d015…6db、phase0 11/11・phase1 3/3、fault-injection 6件 PASS。
- **PENDING/BLOCKED**: T13/T17 実外部疎通、Phase 5/6、T09 のタスク数直接計測・ライタ書込停止の直接試験。


### 4am. Phase 7a-1 資源管理と停止安全性の品質保証（2026-12-05）

- **ICMP 限定残修正**: `IcmpEchoRequest.deadline` をキュー投入時点（run_session）で設定し絶対期限管理。期限切れ要求はソケット生成前に破棄。`timeout_at` の外側期限（`Err(())`）と内側 I/O エラー（`Ok(Err(_))`）を区別して debug ログ。送信は全長（`n==echo.len()`）を確認。応答配送前に stop/セッション失効を確認（`try_send` は満杯/クローズで破棄）。外部 Identifier は Reply ヘッダから取得（kernel 割当、接続済みソケットで対応）。
- **資源回収・停止安全性**: 既存の `Usernet` 所有・`abort_and_join`・`ServerHandle` キャンセル安全・`SessionGate` 失効・終了順序を維持（R07b2/R08b-2/R08b-2a）。連続再接続リーク検査 `repeated_reconnect_does_not_leak_fds_or_ips`（5 サイクル、`/proc/self/fd` で fd 増加を検査、同一仮想 IP 再利用、サーバー生存）を追加。
- **試験**: `tests/session_teardown.rs` に再接続リーク試験追加。ICMP は `usernet` 単体（`rate_allow_limits_per_window`, `verify_icmp_reply_matching`, `parse_icmp_echo_request_rejects_bad_checksum` 等）＋`tests/icmp_echo.rs` 6件。実 Ping Socket 応答・同時要求/期限/枠再利用の直接実測は環境 BLOCKED（純粋関数＋構造で担保）。
- 実測: host `cargo test` ok、musl `cargo test` ok、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,400,832 bytes sha256 13a44247…77f、phase0 11/11・phase1 3/3、fault-injection 6件 PASS。
- **PENDING/BLOCKED**: T09 のトキオタスク数直接計測・ライタ書込停止の直接試験、T13/T17 実外部疎通、Phase 5/6、Phase 7a-2（残存品質保証）。

### 4an. Phase 7a-1 部分完了の残課題（2026-12-05 独立レビュー）

- **Phase 7a-1 は部分完了**。ICMP の期限・送信エラー処理は改善されたが、資源回収の本体コード改修は未着手。
- spawn_base → Usernet::shutdown の子タスク回収結果の伝播は未実装。
- Supervisor の abort_all 後の join 確認は未実装。
- 親子タスクの停止期限整合は未達。
- SessionGate 失効後の通常データ配送停止は未達。
- ICMP の外部 Identifier 取得値は照合されていない。
- FD リーク試験（repeated_reconnect_does_not_leak_fds_or_ips）は簡易試験であり、完全な資源回収証明ではない。
- 次セッションは Phase 7a-1b から再開する。従来の未達条件・BLOCKED 条件は維持。

### 4ao. Phase 7a-1b 子タスク回収結果の伝播と Supervisor 停止処理（2026-12-05）

- **Usernet 回収結果の伝播（`src/usernet.rs`）**: トップ `JoinSet<()>` を `JoinSet<bool>` に変更。`spawn_base` は各ベースタスクの終了を `true`（clean＝協調停止で子タスク回収確認済）／`false`（マネージャ異常終了・子タスク回収未確認・panic・強制 abort）に分類して返す。`false` は従来どおり `fatal` チャンネルへも通知（稼働中セッション用）。`Usernet::shutdown` は各マネージャの `bool` を集約し、`all_clean && !forced` の時のみ `true` を返す。期限超過で `abort_all` した場合は `forced=true` とし、回収未確認・異常終了・強制 abort を正常回収と混同しない。`shutdown_result` による冪等性は維持（再呼び出しで初回結果を保持）。
- **Supervisor 停止処理（`src/serve.rs`）**: `SHUTDOWN_GRACE` を 3s→5s に延長し、worst-case のセッション teardown（NAT 2s＋writer 2s＝4s）を**超える**よう親子期限を整合。新たに `SUPERVISOR_ABORT_GRACE`（2s）を導入。協調ドレインが `SHUTDOWN_GRACE` を超えた場合は `abort_all()` 後、**有限期限内で `join_next` により回収確認**を実施。回収未確認時は `tracing::error!` で明示（成功として扱わない）。`SUPERVISOR_HARD` を 6s→9s（`SHUTDOWN_GRACE + SUPERVISOR_ABORT_GRACE` を包含）に整合。panic/abort タスクの SessionMeta は `task_to_session` から回収。
- **fault-injection フック（test-only, `#[cfg(feature = "fault-injection")]`）**: `SSTP_FAULT_FAIL_CHILD_RECLAIM`（UDP マネージャの子タスク回収を未確認として報告）、`SSTP_FAULT_SLOW_SESSION`（セッションを SHUTDOWN_GRACE 超過まで停止に応答させず supervisor の abort 経路を強制）。本番バイナリには影響しない。
- **試験**:
  - `usernet` 単体2件（`shutdown_clean_is_true_and_idempotent`, `shutdown_propagates_child_reclaim_failure`）：clean 時 `true`・冪等、子タスク回収未確認が `Usernet::shutdown` の戻り値 `false` へ伝播し再呼び出しでも失われないことを直接検証。
  - `tests/fault_injection.rs` 8件（既存6＋`supervisor_aborts_after_deadline_and_confirms_reaping`, `child_reclaim_failure_propagates_without_regression`）：停止期限超過時に abort 後の回収確認で shutdown が完了し listener 破棄・ランタイム生存、子タスク回収失敗が他セッション・既存 UDP 通信に回帰しないことを実証。
- 実測: host `cargo test` ok（lib 129 + fault_injection 8(feature) + 他）、musl `cargo test` ok、musl fault-injection 8件 ok、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,409,056 bytes sha256 5d006aba…c2af、phase0 11/11・phase1 3/3。
- **PENDING/BLOCKED**: トキオタスク数の直接計測・ライタ書込停止の直接試験（T09 の残）、回収未確認（unconfirmed reaping）の決定的 fault（unabortable タスクは current-thread runtime で deadlock するため構造実装＋ログで担保、決定的試験は PENDING）、T13/T17 実外部疎通、Phase 5/6、Phase 7a-2。

### 4ap. Phase 7a-1c 停止期限整合とキャンセル安全性（2026-12-05）

- **停止期限の整合（`src/serve.rs`）**: 各段階の最大待機時間を明示定数化。`SESSION_TEARDOWN_GRACE`(2s: NAT 協調/writer 協調/NAT abort-join)、`WRITER_ABORT_JOIN_GRACE`(2s: writer abort-join)。`SESSION_TEARDOWN_MAX` を各段階の**和**（=8s）として導出。`SHUTDOWN_GRACE` を `SESSION_TEARDOWN_MAX+1`(=9s) と**導出**し親子期限を整合（単なる延長ではなく子 worst-case を包含）。`SUPERVISOR_HARD` を `SHUTDOWN_GRACE+SUPERVISOR_ABORT_GRACE+1`(=12s) と導出。`SUPERVISOR_ABORT_JOIN_GRACE`(2s) を新設。
- **無期限待機の排除**: PPP writer の abort 後 join に `WRITER_ABORT_JOIN_GRACE` を適用（未確認は debug ログ、正常終了扱いしない）。`ServerHandle::shutdown` の `SUPERVISOR_HARD` 超過後の supervisor abort join と reloader abort join に `SUPERVISOR_ABORT_JOIN_GRACE` を適用（未確認は error/debug ログ）。`AbortOnDrop` によるキャンセル安全性は維持。
- **Usernet::shutdown のキャンセル安全性（`src/usernet.rs`）**: `all_clean`/`forced` を関数ローカルから `self.shutdown_all_clean`/`self.shutdown_forced` に移し、協調ドレイン中に取得した失敗結果・強制フェーズ突入がキャンセルで失われないようにした。再呼び出しは `shutdown_result` 未設定なら `self` の状態から再開。`slow_manager` テストフック（stack-output マネージャが停止時に 5s  lingering）を追加。
- **停止試験の証拠強化（`src/serve.rs` の `fault_counters`, test-only）**: `SUPERVISOR_ABORT_PATH`（abort 経路進入回数）と `SUPERVISOR_REAPED_AFTER_ABORT`（abort 後 join された接続タスク数）を `#[cfg(feature = "fault-injection")]` で公開。`supervisor_aborts_after_deadline_and_confirms_reaping` で listener 消失に加え `abort_path()==1` と `reaped_after_abort()>=1` を検証（実行不能な故障でランタイムをデッドロックさせない）。
- **試験**: `usernet` 単体3件（`shutdown_clean_is_true_and_idempotent`, `shutdown_propagates_child_reclaim_failure`, `shutdown_cancel_preserves_failure_result`：失敗取得→別マネージャ待機中にキャンセル→再実行で `false`）。`serve` 単体1件（`shutdown_deadlines_are_aligned`：各段階和＝SESSION_TEARDOWN_MAX、SHUTDOWN_GRACE>MAX、SUPERVISOR_HARD>SHUTDOWN+ABORT）。`tests/fault_injection.rs` 8件（強化版 `supervisor_aborts_after_deadline_and_confirms_reaping` 含む）。
- 実測: host `cargo test` ok（lib 129 + fault_injection 8(feature) + 他）、musl `cargo test` ok、musl fault-injection 8件 ok、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,413,216 bytes sha256 f568d9b9…2535、phase0 11/11・phase1 3/3。
- **PENDING/BLOCKED（次工程へ引き継ぎ）**: SessionGate 失効後の通常データ配送停止、ICMP 外部 Identifier 照合、トキオタスク数直接計測・ライタ書込停止の直接試験、回収未確認の決定的 fault、T13/T17 実外部疎通、Phase 5/6、Phase 7a-2。

### 4aq. Phase 7a-1d SessionGate 失効とデータパス停止（2026-12-05）

- **SessionGate 適用範囲の厳密化**: 通常 IPv4 入力（`router.route` 直前）、Router から宛先セッションへの配送（`Router::deliver` で宛先 `SessionGate` を検査）、Usernet 入力（`inject`/`inject_icmp_echo`）と応答配送（stack-output → PPP tx）、外部 TCP/UDP/ICMP の新規ソケット生成直前（`tcp_conn`/`udp_relay`/`icmp_echo_task`）、PPP Writer の通常データ送信直前、で `network_ready()` を検査。失効後の新規処理を拒否。`Router::Endpoint` に `SessionGate` を保持し配送前に検査。ロック保持中の `.await` なし。進行中 I/O は停止通知＋有限期限で終了（既存 OS 送信は取消不能）。
- **Writer の終了処理（`src/serve.rs`）**: 通常データと終了制御フレームを**別キュー**に分離（data: 通常＋非終了制御、term: CallDisconnectAck/CallAbort/LCP TerminateAck）。`writer_loop` は `biased` select で term を優先し、満杯 data キューに阻害されない。Gate 失効後は未送信通常データを破棄（`continue`）。term は常に送信後 writer 終了（後続フレームを連結しない）。書込途中でエラー/期限切れなら `Err` で writer 終了し接続を閉じる（不完全フレームへの連結なし）。単一 Writer 所有を維持。`write_frame` に有限期限、test-only `stall_writer` で書込停止を 500ms で再現。
- **試験**:
  - `serve` 単体4件（`writer_discards_data_after_gate_close`, `writer_sends_terminate_after_gate_close`, `writer_terminate_not_blocked_by_full_data_queue`, `writer_stalled_write_ends_in_finite_time`：実 duplex I/O 境界で通常データ破棄・term 送信・満杯キュー非阻害・有限終了）。
  - `tests/fault_injection.rs` 9件（`stalled_writer_ends_session_and_bob_continues` 追加：実 SSTP/UDP 通信中に書込停止→有限終了、Bob の実通信継続）。
  - TCP/UDP 切断回収・他セッション継続・同一仮想IP再割当時の旧応答非混入は既存 `session_teardown`/`fault_injection`/`udp_flow_limit` で維持（回帰なし）。
- 実測: host `cargo test` ok（lib 133 + fault_injection 9(feature) + 他）、musl `cargo test` ok、musl fault-injection 9件 ok、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,429,600 bytes sha256 410635e7…a566、phase0 11/11・phase1 3/3。
- **PENDING/BLOCKED（次工程へ引き継ぎ、削除しない）**: ICMP 外部 Identifier 照合、TTL/MTU/DF エラー、fuzzing、TLS 残試験、OCI 化、トキオタスク数直接計測・ライタ書込停止の直接試験（構造試験で担保）、回収未確認の決定的 fault、T13/T17 実外部疎通、Phase 5/6、Phase 7a-2。

### 4ar. Phase 7a-2a IPv4ルーティング境界とICMPの完成（2026-12-05）

- **SessionGate 限定残修正（`src/router.rs`, `src/usernet.rs`）**: `Router::route` の送信元セッション gate 検査、`inject` キュー→stack 投入前、既存 UDP フローへのデータ投入前、UDP bind/connect 後、ICMP Echo Reply 配送直前で `network_ready()` 検査。開始済み I/O と失効後の新規処理を区別（既存送信は取消不能、新規は拒否）。
- **ICMP 外部 Identifier 照合（`src/usernet.rs`）**: Linux Ping Socket の Identifier は getsockname（socket2 `local_addr().as_socket_ipv4().port()`）で取得。送信・受信とも取得した Identifier を使用し、`verify_icmp_reply(icmp, ident, ext_seq, payload)` で Identifier を照合（不一致は拒否）。Identifier 取得不可時は中継しない（擬似成功なし）。Raw Socket・権限昇格なし。
- **TTL/MTU/DF の ICMP エラー（`src/router.rs`）**: ピア転送時、TTL 満了（hop<=1）で ICMP Time Exceeded（Type 11 Code 0）、DF 付きで宛先 recv_mru（=next-hop MTU、既知値）超過で ICMP Destination Unreachable / Fragmentation Needed（Type 3 Code 4, Next-Hop MTU）。元 IPv4 ヘッダ+8B を引用、IPv4/ICMP チェックサム計算、宛先セッション recv_mru 制限（`deliver`）。ローカル宛て（server_ip）は TTL 非減算・エラー非生成、外部 NAT は新 OS ソケット方式のため TTL/MTU を推測した偽エラーを返さない。ICMP エラーへのエラー応答（type 3/4/5/11/12）は抑止。フラグメント再構成・汎用 ICMP プロキシなし。
- **試験**:
  - router 単体（実 IPv4 バイト列・チェックサム検証）: `ttl_one_forwarded_sends_time_exceeded`, `ttl_two_forwarded_normally`, `df_over_next_hop_mtu_sends_frag_needed`, `df_at_next_hop_mtu_forwarded`, `non_df_over_mtu_dropped`, `icmp_error_in_response_to_error_suppressed`, `source_gate_not_ready_dropped`（既存 `per_session_recv_mru_forward`/`invalid_external_packets_dropped_before_nat` を新 TTL/DF 意味に更新）。
  - usernet 単体: `verify_icmp_reply_rejects_wrong_ident`, `real_ping_socket_identifier_matches`（Ping Socket 利用不可環境では BLOCKED 記録、擬似成功なし）。
  - 既存 TCP/UDP/内部 ping 回帰なし（host/musl 全回帰）。
- 実測: host `cargo test` ok（lib 140 + fault_injection 9(feature) + 他）、musl `cargo test` ok、musl fault-injection 9件 ok、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,429,600 bytes sha256 b61b6489…1fff、phase0 11/11・phase1 3/3。
- **PENDING/BLOCKED（次工程 Phase 7a-2b へ引き継ぎ）**: 実 Ping Socket 疎通（`ping_group_range` 空で BLOCKED）、fuzzing、TLS 残試験、OCI 化、トキオタスク数直接計測・ライタ書込停止の直接試験、回収未確認の決定的 fault、T13/T17 実外部疎通、Phase 5/6。

### 4as. Phase 7a-2b パーサー・入力境界・fuzzing（2026-12-05）

- **IPv4/ICMP 限定残修正（`src/router.rs`, `src/usernet.rs`）**: TTL/MTU エラー判定前に宛先セッションの有効性（登録∃∧gate ready）を確認、登録消失時は MRU=0 を代入せず破棄（偽の Frag Needed 非生成）。送信元/宛先の unspecified・multicast(224/4)・broadcast(255.255.255.255) を拒否。ICMP エラー・不正 ICMP（チェックサム不正/解析不能）へのエラー生成を抑止（`should_suppress_icmp_error`）。ICMP エラー生成に有限レート制限（`ICMP_ERR_RATE=10`/秒, 固定窓）。外部 NAT の TTL=0/1 は新 OS ソケット方式のため中継（偽エラー非生成）を採用・文書化・試験。ICMP Echo Reply 配送直前に絶対期限を再確認。
- **fuzzing（T11）**: cargo-fuzz/libFuzzer は本環境で利用不可（nightly ツールチェーン無し・offline）。理由を記録し、固定 seed の xorshift64* による再現可能な疑似ランダム入力試験（実本番パーサーを直接検証、test-only 再実装なし）と境界値試験を追加。対象: `sstp::parse_frame`, `sstp::parse_http_head`, `sstp::validate_message`, `ppp::split/parse_lcp/parse_options/parse_ipcp_configure/parse_chap`, `router::Router::route`, `crypto_binding::verify_compound_mac_sha256/compound_mac_sha256`, `serve::parse_icmp_echo_request/is_icmpv4_packet`, `usernet::verify_icmp_reply`。各パーサ 12,000 反復、panic を `catch_unwind` で検出（発見時は最小入力を出力）。代替試験のみで本来の fuzzing 完了とはしない。
- **試験**:
  - `tests/fuzz_smoke.rs`: `fuzz_sstp_parse_frame`, `fuzz_sstp_parse_http_head`, `fuzz_sstp_validate_message`, `fuzz_ppp_parsers`, `fuzz_crypto_binding`, `boundary_sstp_lengths_and_attrs`, `boundary_http_head`（7件）。
  - `router` 単体: `fuzz_route_no_panic`, `boundary_ipv4_truncations_no_panic`, `special_source_and_dest_rejected`, `icmp_error_rate_limited`, `dst_registration_gone_no_error`, `external_ttl_zero_and_one_relayed`（既存23件＋6件）。
  - `serve` 単体: `fuzz_icmp_parsers_no_panic`。`usernet` 単体: `fuzz_verify_icmp_reply_no_panic`。
- 実測: host `cargo test` ok（lib 150 + fuzz_smoke 7 + fault_injection 9(feature) + 他）、musl `cargo test` ok、musl fault-injection 9件 ok、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,429,600 bytes sha256 d664d820…5ca、phase0 11/11・phase1 3/3。
- **PENDING/BLOCKED（次工程 Phase 7a-3 へ引き継ぎ）**: 実 Ping Socket 疎通（BLOCKED）、本来の coverage-guided fuzzing（cargo-fuzz/nightly 不可）、TLS 残試験、OCI 化、長時間運転、トキオタスク数直接計測・ライタ書込停止の直接試験、回収未確認の決定的 fault、T13/T17 実外部疎通、Phase 5/6。

### 4at. Phase 7a-3a TLS世代管理と証明書更新の最終品質保証（2026-12-05）

- **T27 実証（`tests/tls_generation.rs`）**: `established_session_survives_reload_with_tcp_udp`（A 確立→B 更新→**実 UDP/TCP 中継継続**・新規=B, LCP Echo のみを証拠にしない）、`reload_during_ppp_auth_binds_crypto_to_a`（TLS=A 確立後 PPP 認証中に B 更新→**A の leaf ハッシュで Crypto Binding 成功**）。
- **T28 実証**: `one_sided_and_missing_reloads_keep_old_then_recovers`（cert 片側・key 片側・鍵消失・不一致で旧世代維持→有効 B で回復）。既存 `invalid_reload_keeps_old_then_recovers`（破損鍵）・`tls` 単体（期限切れ/未有効/名前不一致/サイズ超過/鍵不一致）で補完。
- **T29 実証**: `rename_replacement_reload`（rename 置換検出）、`symlink_switch_reload`（**ローカル FS での Secret 相当シンボリックリンク切替**検出、実 K8s は BLOCKED）、`tls::tests::same_mtime_content_change_applies`（**同一 mtime での内容変更を内容ハッシュで検出**）、`tls::tests::no_change_cycles_no_regeneration`（**変更なし監視周期で世代非増加**）。
- **T30/監視品質（`src/tls.rs` 単体）**: `no_valid_pair_fails_initial_load`（有効組なし初回拒否）、`reload_keeps_old_on_expired_candidate`（期限切れ候補で旧維持）、`TlsGeneration::is_valid_at`（接続毎期限）、`reloader_ends_on_shutdown`（ServerHandle 停止で監視タスク終了）。init/check-config は監視非起動（既存構造）。
- 実測: host `cargo test` ok（lib 153 + tls_generation 8 + fuzz_smoke 7 + fault_injection 9(feature) + 他）、musl `cargo test` ok、musl fault-injection 9件 ok、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、**7,429,600 bytes sha256 d664d820…5ca（7a-2b と同一: 変更は test-only のため本番バイナリ不変）**、phase0 11/11・phase1 3/3。
- **PENDING/BLOCKED（次工程 Phase 7a-3b へ引き継ぎ）**: 実 Kubernetes クラスタ試験（BLOCKED）、本来の coverage-guided fuzzing（BLOCKED）、実 Ping Socket 疎通（BLOCKED）、TLS 残試験（実クライアント A/B 分離の完全版）、OCI 化、長時間運転、トキオタスク数直接計測・ライタ書込停止の直接試験、回収未確認の決定的 fault、T13/T17 実外部疎通、Phase 5/6、CLI 本体改修（次工程）。

### 4au. Phase 7a-3b CLI・初期設定・設定検証の品質保証（2026-12-05）

- **hash-password（T19, `tests/cli_pty.rs`）**: 実バイナリをPTY（`script`）から起動。`hash_password_pty_happy`（非表示・二度入力・正しいTOML・NTハッシュが実MS-CHAPv2検証を通過・秘密非出力）、`hash_password_rejects_bad_inputs`（不一致・無効ユーザー名exit2・TTYなし非ゼロ）、`hash_password_too_long_rejected`。
- **init（T22/T23）**: `init_defaults_pty`（空Enterで完全生成・7.1既定一致・dir0700/secret0600/公開0644・check-config OK・生成nt_hashが実認証で有効）、`init_rejects_existing_and_no_tty`（既存dir拒否・既存ファイル不変・TTYなし非ゼロ・dir未作成）、`init_existing_mode_copies_pair`（T25: 正常コピー・元不変・秘密鍵0600・test-ca非生成）。
- **TLSファイル生成（T24, `tls_test_mode_chain_and_handshake`）**: CAとサーバー鍵が別・CA秘密鍵非出力・SAN localhost・ServerAuth EKU・有効期間・鍵一致・**生成CAを信頼した実TLSハンドシェイク成功・未信頼/名前不一致失敗**（証明書検証は無効化しない）。
- **check-config/設定境界（T20, `check_config_rejects_bad_users`, `config_rejects_bad_virtual_ips`）**: 正常受理・重複IP拒否・不正nt_hash拒否（秘密非出力）・unspecified/multicast/broadcast/loopbackの仮想IP拒否・pool禁止範囲拒否。
- **本体修正（最小）**: `src/init.rs` の `ask!` でEOF（read_line=0）をErrで拒否（無限ループ防止）。`src/config.rs` に server_ip/pool の unspecified/multicast/loopback 拒否。`src/router.rs` の宛先 unspecified 拒否追加、`router_ab` 試験ヘルパーを `mem::forget` から通常のRAII所有へ修正。
- **試験区分**: 単体（config/users/tls）／実バイナリPTY（hash-password/init）／実TLS接続（生成CA）／実K8s（BLOCKED）を区別。
- 実測: host `cargo test` ok（lib 153 + cli_pty 9 + tls_generation 8 + fuzz_smoke 7 + fault_injection 9(feature) + 他）、musl `cargo test` ok、musl fault-injection 9件 ok、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、**7,429,600 bytes sha256 20830fee…fb6**、phase0 11/11・phase1 3/3。
- **PENDING/BLOCKED（次工程 Phase 7a-3c へ引き継ぎ）**: 実 Kubernetes クラスタ試験（BLOCKED）、本来の coverage-guided fuzzing（BLOCKED）、実 Ping Socket 疎通（BLOCKED）、TLS 残試験、OCI 化、長時間運転、トキオタスク数直接計測・ライタ書込停止の直接試験、回収未確認の決定的 fault、T13/T17 実外部疎通、Phase 5/6、資源直接計測・TLS運用品質残修正（次工程）。

### 4ap. Phase 7a-3b-1 CLI安全性の限定残修正（2026-12-05）

- **init のファイル保護（`src/init.rs`）**: `generate` はディレクトリ作成失敗時に削除処理を行わない。作成成功後のみ、この実行が作成したファイル（users/key/cert/config/test-ca）だけを `remove_file` し、`remove_dir`（空の場合のみ成功）でディレクトリを回収。既存dir・symlink・競合による作成失敗で既存データを保護。`generate_cleans_up_on_validation_failure`（検証失敗で回収）、`generate_preserves_existing_dir_and_symlink`（既存dir・symlink不変）で試験。
- **対話入力の安全性（`src/init.rs`）**: 非機密の設定概要＋最終確認 yes/no（`ask_confirm`）を実装。no/EOF/中断で何も生成しない（`init_final_confirm_no_generates_nothing`）。未知の証明書モード・yes/no・ICMPモードを有限再試行で拒否。通常入力の行長（`MAX_LINE`）と再試行回数（`MAX_RETRIES`）を有限化。パスワードの一時バッファ（確認入力・opts.password）を `zeroize`。
- **設定境界（`src/config.rs`, `src/users.rs`, `src/router.rs`）**: Router 宛先 0.0.0.0 拒否を本体実装（`dst_unspecified_dropped`）。仮想IP検証を `is_unicast_host` で動的プール・固定IP共通化（users は network/broadcast も併用）。プール両端でなく禁止範囲との交差を確認（`range_has_forbidden`, `config_rejects_pool_intersection`）。max_clients/TCP・UDPフロー上限・各種時間設定に安全上限（`config_rejects_excessive_limits`、各項目固有の理由で拒否）。Semaphore/Instant の生成・加算でpanicしない（上限で担保）。
- **試験判定**: PTY試験はstdout/stderrを確認、timeout強制終了を入力拒否と混同しない、CLI引数をクォート。T11/T19/T20/T22/T23/T24/T25/T27〜T30の未実証条件を記録。
- 実測: host `cargo test` ok（lib 154 + cli_pty 15 + tls_generation 8 + fuzz_smoke 7 + fault_injection 9(feature) + 他）、musl `cargo test` ok、musl fault-injection 9件 ok、clippy -D warnings clean（default/feature）、fmt clean、musl static-pie no PT_INTERP/DT_NEEDED、7,433,696 bytes sha256 c1beac08…c41f5、phase0 11/11・phase1 3/3。
- **PENDING/BLOCKED（次工程 Phase 7a-3c へ引き継ぎ）**: 実 Kubernetes クラスタ試験（BLOCKED）、本来の coverage-guided fuzzing（BLOCKED）、実 Ping Socket 疎通（BLOCKED）、TLS 残試験、OCI 化、長時間運転、トキオタスク数直接計測・ライタ書込停止の直接試験、回収未確認の決定的 fault、T13/T17 実外部疎通、Phase 5/6、資源直接計測・TLS運用品質残修正（次工程）。

## 5. 未検証・BLOCKED

### 4h. 独立レビュー R01 対応（2026-12-04）

- **R01-01 SSTP wire（P0）**: `src/sstp.rs` を MS-SSTP §2.2.1〜2.2.4 準拠に全面修正。
  4B共通ヘッダ（Version 0x10 / C=bit0 / 12bit Length）、制御8B固定部、データは4Bヘッダ+PPPフレーム、
  属性=Reserved(1)+ID(1)+LengthPacket(2)。`Frame::Control/Data` 分離、`Incomplete/Invalid` 区別、
  分割/結合受信、ビルダ側長さ超過エラー。**独立固定ベクタ**（MS-SSTP §3.2.5.2 の112B Call Connected SHA256）で
  nonce/cert hash/MAC 抽出＋Compound MAC 検証を追加（自作roundtripのみに非依存）。
- **R01-02 MS-CHAPv2（P0）**: `*_from_hash` API 追加（NTハッシュのみで Authenticator Response／検証完結）。
  `mppe::asymmetric_start_key` を Result 化（不正lenでpanic防止）。`server_hlak`/`client_hlak` 追加。
  `auth::random_peer_challenge/random_nonce`（OS乱数）。RFC2759 §9.2 で from_hash を直接検証。
- **R01-03 PPP CHAP/LCP（P0）**: Success/Failure=4Bヘッダ+Message（ValueSizeを挿入しない）。`build_chap_success`
  は生20Bを取り二重S=を防止。`Chap` を ChallengeResponse/Message に分離、Response ValueSize=49 検証。
  LCP Code-Reject=7 / Protocol-Reject=8 に修正。`build_chap_failure`（E/R/C/V/M）。
- **R01-04 IPCP（P0）**: オプションを順序保持で解析（型/長さ/重複検証）。Ack/Nak/Reject ビルダ追加。
  DNS(0x81/0x83)・IP-Address(0x03) 対応。
- **R01-05 HTTP/ゲート（P0）**: `parse_http_head` で HTTP/1.1・SSTP_DUPLEX_POST・標準URI・
  Content-Length=u64::MAX・Transfer-Encoding矛盾・ヘッダ数/サイズ制限。残余バイト保持。
  `src/session.rs` に `SessionGate`（認証∧CryptoBinding∧LCP∧IPCP∧IP予約∧!closing）追加。
- **R01-06 TLS（P1）**: `std::sync::RwLock`（current()非panic）、ファイル内容SHA-256（cert+key両方）、
  `read_bounded`（読込前サイズ制限）、単一スナップショット読込（TOCTOU回避）、reload直列化Mutex、
  `shutdown()`、resumption無効（NoServerSessionStorage）・0-RTT無効、x509-parserで有効期間/SAN/EKU検証、
  init CA を `BasicConstraints::Constrained(0)`＋明示的validity。
- **R01-07 設定/ユーザー（P1）**: server_ip がプール内/ネットワーク/ブロードキャストを拒否、DNS IPv4限定、
  固定IPのネットワーク/ブロードキャスト/プール内拒否、User の Debug で nt_hash 秘匿。

試験: `cargo test` 68 lib + 統合（host/musl）ok、clippy -D warnings clean、fmt clean、
musl release static（no DT_NEEDED）で phase0 11/11・phase1 3/3。

### 4i. Phase 3 serve 結合（2026-12-04）

- `src/serve.rs`：非特権TCP待受＋TLS終端（接続ごとに不変のTLS世代、`is_valid_at`で期限切れ新規拒否）＋HTTP `SSTP_DUPLEX_POST`解析（残余保持）＋Call Connect Ack（Random Nonce＋CB Request=SHA256）。`run`/`run_on`分離。PPP/LCP/MS-CHAPv2/Crypto Binding/IPCPは次段（fail-closed）。
- `src/main.rs`：`serve --config PATH`追加。
- 独立試験 `tests/serve_handshake.rs`：init test証明書→通常検証TLSクライアント→HTTP＋Call Connect Request→Ack受信、CB Request(SHA256,36B)検証。
- 到達：TCP→TLS(通常検証成功)→HTTP→Call Connect Ack。未達：PPP LCP／MS-CHAPv2／Authenticator Response／HLAK／CB検証／IPCP／IP予約／データ転送（PENDING）。
- 実測：host/musl test ok（74 lib+serve 1+phase0/1/2）、clippy/fmt clean、musl static-pie 6,806,624B、no PT_INTERP/DT_NEEDED、phase0 11/11・phase1 3/3。

## 5. 未検証・BLOCKED

- Docker/Podman/Kubernetes コンテナ試験（ランタイム未インストール）。
- 外部 Ping Socket 実疎通（`ping_group_range` が空）。
- Windows 標準 SSTP クライアント相互運用（Windows 実機なし）。
- バイナリサイズ・メモリ・性能（未測定、Phase 7）。
- 依存のライセンス/脆弱性監査（未実施、Phase 7）。
- hash-password の非表示性（エコー無効化）は rpassword に依存。PTY 試験では harness 側の
  エコーが残るため、実端末での無エコー表示は rpassword の保証に委ねる（T19 の機能面は PASS）。

## 6. 次に実行すべき作業（Phase 3）

1. TLS 証明書読込・検証・世代交換（`src/tls.rs`）：起動時/定期ポーリング、SHA-256内容比較、
   `RwLock<Arc<TlsGeneration>>`、失敗時旧世代維持、期限切れ新規拒否（T27〜T30）。
2. SSTP 用 HTTP（httparse）と SSTP パケット/状態機械（`src/sstp/`）：Call Connect Request/Ack、
   Call Connected、Crypto Binding 検証、Abort/Disconnect、分割入力（T04, T12）。
3. PPP LCP/IPCP/MS-CHAPv2 統合（`src/ppp/`）：Identifier照合、再送、拒否、認証前IP拒否。
4. `init` 対話 CLI（`src/init.rs`）：既定値、1ユーザー生成、test/existing 証明書、上書き防止、
   最小権限（T22〜T26）。
5. `check-config`（T20）。`docs/TEST_MATRIX.md` の T04/T12/T20/T22〜T31 を実装・試験。

### 4ay. 新VPS移行・egress自動検出・musl設定・CI構成（2026-12-05）

- **環境差分（実測）**: Ubuntu 24.04.5 / カーネル7.0 / 2コア / ~952MiB RAM / 2GiB swap / 空き22GiB / Rust 1.100.1（固定）/ musl導入済・musl-gccあり / Ping Socket不可（`ping_group_range`空）/ 非ループバックIPv4 192.168.0.158（ens3）/ docker・podmanなし / `gh`認証済（workflow scope）/ origin=GitHub private、localは `a795312` に同期。
- **egress解決（`tests/common/mod.rs::egress_ipv4_opt()`）**: 旧ハードコード `192.168.3.230` を排除。`SSTP_TEST_EGRESS_IP` 明示時は bind＋self-connect の**通信先妥当性**を検証（不正は設定エラーで FAIL）→ 未設定時は非ループバック主IPv4をUDP connect（TEST-NET-3宛、無送信）で自動検出。自動検出不能時のみ `None`→各テストが `BLOCKED:` を出して return（**BLOCKED と FAIL を区別**）。8ファイルのローカル `egress_ip()` を削除し `egress_ipv4_opt()` の match ブロックへ置換、`usernet_integration.rs` に `mod common;` 追加。
- **musl設定（`/.cargo/config.toml`）**: `linker=musl-gcc`、`CC/AR_x86_64_unknown_linux_musl` をコミット。新規チェックアウトで再現可能、hostビルド無影響。
- **CI構成（`/.github/workflows/ci.yml`, `/Dockerfile`, `/.dockerignore`）**: fmt / clippy(default+feature) / test-host / test-musl / fault-injection(単一スレッド) / release-musl(readelf PT_INTERP・DT_NEEDED無/file/ldd/sha256/phase0・phase1) / container(scratch・非root・全Cap剥奪・read-onlyで`--version`・`phase0-selftest`・`check-config`・**実TLSハンドシェイク**まで実行)。`CARGO_BUILD_JOBS=2`/`RUST_TEST_THREADS=2`。秘密情報はCIに設定しない。Ping Socketは`auto`縮退維持、sysctl変更・Capability追加不要。**PASS**（run `47529747740`、7/7）。
- **CIで発見した製品欠陥の修正（`src/init.rs`）**: test モードの CA とサーバー証明書が両方空DNで既定subject同一→opensslがCA署名リーフを自己署名と誤認（verify error 18）。識別可能なCN（CA=`sstp-usernet test CA`、サーバー=`server_name`）を設定し、全検証者で曖昧でないチェーンに修正（CA鍵は非保存のまま）。T24（rustls）も維持。
- **CI厳格BLOCKED判定**: test-host/test-musl/fault-injection で `--nocapture` 出力に `BLOCKED:` があればジョブ失敗（必須試験のBLOCKEDを成功扱いしない）。
- **否定試験のPASS記録**: 明示不正IPの使用不能拒否は否定試験の **PASS**（FAIL ではない）。
- **TLS接続とVPN実通信の区別**: container のTLSハンドシェイク成功は「TLS接続成功」。SSTP認証・内部・外部TCP/UDP実通信は Phase 5 独立クライアントで別途検証（**未実施**）。
- **実測（fmt/compile/run を分離）**: `cargo fmt --all -- --check` **PASS**（clean）。`cargo test --locked --no-run` **PASS**（exit 0 / 0 warnings / 0 errors、22テストターゲット）。実行試験 `external_udp_and_tcp_via_sstp` **PASS**（自動検出→外部中継成功）。明示不正値 `SSTP_TEST_EGRESS_IP=10.255.255.1` は**FAIL**（設定エラー、BLOCKED と区別）。CI 全7ジョブ **PASS**。
- **状態**: fmt/compile/実行(1件)/CI 全ジョブ は **PASS**。Ping Socket実疎通・Windows実機・ローカルコンテナ・実K8sは **BLOCKED**。長時間運転・資源直接計測・OCI最終化・Phase5/6 は **未実施**。低メモリを理由に仕様・安全性・試験を緩和していない。