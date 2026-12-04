# sstp-usernet — 開発進捗 (PROGRESS)

> 本ファイルは作業の永続化用。長時間作業・コンテキスト圧縮・別エージェントへの
> 引き継ぎを想定し、フェーズごとに更新する。秘密情報（本番パスワード、NTハッシュ、
> 秘密鍵）は絶対に記録しない。

- 最終更新：2026-12-04
- 現在のフェーズ：**Phase 0 完了 / Phase 1 完了 / Phase 2 開始待ち**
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
| 2 | MS-CHAPv2・鍵導出・Crypto Binding・hash-password | 未着手 | RFC 2759/3079、MS-SSTP テストベクトル |
| 3 | TLS・証明書ホットリロード・HTTP・SSTP・PPP・init | 未着手 | T04, T22〜T31 |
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

## 5. 未検証・BLOCKED

- Docker/Podman/Kubernetes コンテナ試験（ランタイム未インストール）。
- 外部 Ping Socket 実疎通（`ping_group_range` が空）。
- Windows 標準 SSTP クライアント相互運用（Windows 実機なし）。
- バイナリサイズ・メモリ・性能（未測定、Phase 7）。
- 依存のライセンス/脆弱性監査（未実施、Phase 7）。

## 6. 次に実行すべき作業（Phase 2）

1. MS-CHAPv2（RFC 2759）Challenge/Response、Authenticator Response、鍵導出（RFC 3079）。
2. MS-SSTP Crypto Binding（Compound MAC、SHA-256優先）、Nonce・証明書DERハッシュ束縛。
3. `hash-password --user NAME`：TTY非表示二度入力、NTハッシュ（MD4(UTF-16LE)）TOML断片生成、
   秘密消去、共通認証関数との整合。
4. `docs/TEST_MATRIX.md` の T01/T02/T03/T18/T19 を実装・試験。