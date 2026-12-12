# Rootless OCI test results (sstp-usernet)

- 実施日: 2026-12-12
- 作業開始時点 commit: `9348f5abdf794b02b664676a071fb62349440d9b`
- 実行環境: `docs/oci-test-environment.md`（rootless Podman 4.9.3 / pasta + slirp4netns）
- 再実行: `bash tests/oci/run-all.sh`

判定凡例: **PASS** 実施して成功 / **FAIL** 実施して失敗 / **BLOCKED** 環境要因で実施不可（成功扱いしない）/ **NOT RUN** 非特権条件では実施しない。

## 成果物識別子

| 項目 | 値 |
|---|---|
| Git commit（開始時） | `9348f5abdf794b02b664676a071fb62349440d9b` |
| ホスト静的バイナリ SHA-256 | `e8096b4e60316321a000167f696a169ae54fde6736bb520bbaf3fe7311e2c176`（7,504,448 bytes, static-pie, stripped） |
| OCI イメージ | `localhost/sstp-usernet:test` ID `cfe1e4ae1d2efb1fb4f0aa175aee54ba3c114a853d5c2b663021c90ea13d3420`（7,508,694 bytes） |
| イメージ digest | `sha256:74faa7c4ac7375bf3cb79e4f743ff12dd7a12d33da1e8a01b1d59082442a8e8e` |
| イメージ内バイナリ SHA-256 | ホストと一致（`e8096b…2c176`） |
| Alpine digest | `sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc` |
| python:3-alpine digest | `sha256:b46dfd4fb463bacd6f036b9d3aa7022cd407eefcee67e238ae25d8ce5817b4e3` |

## 静的リンク・非特権証跡

- `PT_INTERP` なし / `DT_NEEDED` なし（ホスト・イメージ内双方）: PASS、`ldd` は statically linked。
- イメージ USER `65532:65532`、ENTRYPOINT `/sstp-usernet`、CMD `serve --config /config/config.toml`。
- 製品コンテナ pid 1（ホスト `/proc` 実測）: `Uid/Gid 296603`（container 65532 のマップ先）、
  `CapPrm/CapEff/CapBnd 0000000000000000`、`NoNewPrivs: 1`、inspect `ReadonlyRootfs=true`。

## フェーズ別結果（個別実行）

| Phase | スクリプト | PASS | FAIL | BLOCKED |
|---|---|---:|---:|---:|
| A | `preflight.sh` | 15 | 0 | 0 |
| B | `build-image.sh` | 7 | 0 | 0 |
| C | `smoke-test.sh` | 13 | 0 | 0 |
| D | `network-test.sh` | 15 | 0 | 0 |
| E | `integration-test.sh` | 7 | 0 | 0 |
| F | `icmp-test.sh` | 16 | 0 | 0 |

合計 **73 PASS / 0 FAIL / 0 BLOCKED**。

### Phase A（環境再確認）

podman rootless、userns マッピング、ホスト Ping Socket 生成を確認。
pasta / slirp4netns 両方で非root・全Cap剥奪・NoNewPrivs・読取専用、
TCP(HTTPS)・DNS(UDP)・公開TCPポート到達を確認。
ICMP は両backendとも、許可rangeで **Ping Socket 生成＋実 Echo Reply**、
不許可range（指定 `1 0`、読戻し `65534 65534`）で **permission denied**。
生成可否と Reply 有無は区別して記録した。

### Phase B（製品イメージ）

既存 musl 成果物（再ビルドなし）から既存 `Dockerfile` でビルドし、
イメージ内バイナリ抽出して SHA-256 一致を確認。

### Phase C（基本動作.single image）

`--version` / `--help` / `phase0-selftest` / `phase1-poc` PASS。
`check-config`（コンテナ内）、`hash-password`（PTY、成功時TOML断片／
不一致時失敗・断片なし）、`init`（コンテナ内、0700/0600 を作成時モードで確認、
生成設定の `check-config` PASS）、`serve` + TLS検証、既定netnsでの
`external ICMP Echo disabled` 縮退ログ、graceful stop・資源回収を PASS。

### Phase D（独立通信基盤）

名前付きbridge: TCP echo+half-close、接続拒否、同時5接続、UDP echo、
UDP無応答タイムアウト、HTTP、制御DNS、ICMP許可/不許可を PASS
（決定的・インターネット非依存）。
pasta / slirp4netns 明示: HTTPS・DNS・公開ポートを両backend PASS
（外部確認として分離記録）。

### Phase E（SSTP回帰）

製品コンテナ（名前付きNW）＋ネイティブ同一ハーネス
（`tests/oci_client.rs` → `tests/common`）:

- TLS→HTTP→SSTP→LCP→MS-CHAPv2→Crypto Binding→IPCP→仮想IP割当: PASS
- 基本（内部ping、切断後再接続）、認証失敗（誤PW・未知ユーザー拒否後に正規継続）: PASS
- 2端末間 ICMP Echo 往復: PASS
- 外部TCP/UDP往復・制御DNS応答（VPN経由）: PASS
- ACL: ループバック宛て非中継＋セッション維持: PASS
  （送信元詐称・不正checksum等はネイティブ `usernet_integration` が担保）
- 終了処理: graceful stop、コンテナ除去: PASS

`sstpc`+`pppd` 独立クライアントは **NOT RUN**（TUN・CAP_NET_ADMIN・
/dev/ppp が必要で、rootless 非特権では実行不可。特権追加はしない。
CI `phase5-probe.yml` の既存経路は不変）。

### Phase F（ICMP行列）

| ID | Network | Ping Socket | auto | enabled | disabled |
|---|---|---|---|---|---|
| OCI-ICMP-01 | pasta | 不許可 | 縮退ログ・擬似Replyなし | 起動失敗 | 擬似Replyなし |
| OCI-ICMP-02 | pasta | 許可 | 実Reply | 実Reply | 擬似Replyなし |
| OCI-ICMP-03 | slirp4netns | 不許可 | 同上 | 起動失敗 | 擬似Replyなし |
| OCI-ICMP-04 | slirp4netns | 許可 | 実Reply | 実Reply | 擬似Replyなし |

全ケースでVPN内部ping維持を確認。実Reply時は元の
Identifier/Sequence/ペイロード復元を検証。
「Socket生成成功・外部無応答」は Alpine 較正で BLOCKED 判定する仕組みを実装。
今回は両backendで較正Replyが得られたため未発動（自動判定に委ねる）。
ICMP不可時のTCP/UDP継続は Phase E で担保。

## run-all.sh 通し実行の記録（2026-12-12）

初回通し実行では `integration/two-client` が1回だけ失敗した
（Bob セッション登録前の送信ウィンドウで Echo が未割当として
破棄される競合を、ハーネス側の再送リトライで解消）。
製品側の欠陥ではなく試験ハーネスのタイミング問題であり、
個別実行では再現しなかった。修正後の再実行結果は最終報告に記載する。
その他の5フェーズは通し実行でも全て PASS。

## 変更内容（今回）

製品コード（`src/`）は無変更。追加は試験基盤のみ:

- `tests/oci_client.rs`
- `tests/oci/{lib,preflight,build-image,smoke-test,network-test,icmp-test,integration-test,run-all}.sh`
- `tests/oci/{echo_server.py,net_client.py,README.md}`
- `docs/oci-test-environment.md`, `docs/oci-test-results.md`（本書）

## 未検証・BLOCKED・NOT RUN

| 項目 | 区分 | 理由・代替 |
|---|---|---|
| Windows標準SSTP実機 | BLOCKED | 実機なし（従来どおり） |
| sstpc+pppd（OCI内） | NOT RUN | TUN/特権が必要。CI phase5-probe が代替 |
| Kubernetes実クラスタ | BLOCKED | ランタイムなし。ファイル置換で代替 |
| ホスト ping_group_range 恒常化 | BLOCKED | 一時設定。再起動で失われれば較正が自動で BLOCKED 化 |
| init `existing` モード（OCI） | NOT RUN | testモードを検証。existingはネイティブ試験が担保 |
| 証明書ホットリロード長期（OCI） | NOT RUN | ネイティブ `tls_generation` が担保。OCIはro読込まで |
| テストイメージ digest 固定 | NOT RUN | `latest` 使用しdigest記録。固定は推奨課題 |

## 再実行手順

```bash
bash tests/oci/run-all.sh
# 個別: preflight / build-image / smoke-test / network-test /
#       integration-test / icmp-test
# SSTP_BUILD=1 で再ビルド、OCI_PUBLISH_PORT / OCI_RESULTS_DIR で調整可
```

---

## 新環境での再実行（2026-12-12、host `mail` / Debian 13）

移行先環境（`docs/oci-test-environment.md`「新環境」参照）で中断地点から
再開した実測記録。製品コード `src/` は無変更。

### 成果物識別子（新環境）

| 項目 | 値 |
|---|---|
| Git commit | `28fb4a56158ea9c6cf3908136ac5f6a6dcdb2d63`（branch `handoff/oci-20261212`） |
| フェーズ個別+run-allで使用したバイナリ | SHA-256 `e8096b4e60316321a000167f696a169ae54fde6736bb520bbaf3fe7311e2c176`（7,504,448 bytes。`src/` が `9348f5a` 以降無変更であり cargo fingerprint も現行ソースと一致） |
| 現行ソースからのフレッシュリビルド | SHA-256 `23745b503c7f9634afbc1ad83e343ba6a7c9026645c2be8cd4c8b53af80a2477`（7,504,384 bytes、static-pie、PT_INTERP/DT_NEEDEDなし。差は埋め込みパス等のメタデータのみ） |
| 製品イメージ（フレッシュ） | `localhost/sstp-usernet:test` ID `43798f1d71a14ed1abc4d90697057e44f76ca644a3b123b28f221fe8026d5e2a`、digest `sha256:cc591bd13af029a798ae93ef3cf96eb9a674e0e0aa869086542144f1264a48cc` |
| 製品イメージ（run-all時） | ID `5f3c17ad42203eb0b6e06cceb1c913d719b2f28c9c7709ff58c3d0052c6c65f7`、digest `sha256:64ea3c40ff2717ac4c9645f2f2f9cde3bc327bcc89b7a8d294ca3b0617998e64`（migrate後も同一IDで利用可を確認） |
| Alpine digest | `sha256:9a02d613f3a6d99870f9a9dd74a8cd2fe7cd1e61ff8d0b44381464e26b8b8d0d`（`latest`、再実行時に記録） |
| python digest | `sha256:33739afe4a33b86553ae44e38e31b4b587186adadc77d8199a24207188f77a3b`（`3-alpine`） |
| `deploy/stage/sstp-usernet` | SHA `c483569b…`、旧 `e7824f1` 由来で現行ソースと不一致。最終検証には未使用（フレッシュリビルドを使用） |

静的リンク・非特権証跡（新環境）: PT_INTERPなし / DT_NEEDEDなし /
`ldd` statically linked。製品コンテナ pid 1 は host `Uid/Gid 265531`
（container 65532 のマップ先）、`CapPrm/CapEff/CapBnd 0000000000000000`、
`NoNewPrivs: 1`、inspect `ReadonlyRootfs=true`。

なお移行直後・subuid設定前の preflight は 3 PASS / 0 FAIL / 5 BLOCKED
（イメージunpack時の `lchown: invalid argument`）であり、管理者が
`makoto:200000:65536` を設定し `podman system migrate` を実施した後に
解消した。旧環境のUID/GID・sysctl値は流用していない。

### フェーズ別結果（新環境・個別実行）

| Phase | スクリプト | PASS | FAIL | BLOCKED |
|---|---|---:|---:|---:|
| A | `preflight.sh` | 15 | 0 | 0 |
| B | `build-image.sh` | 7 | 0 | 0 |
| C | `smoke-test.sh` | 13 | 0 | 0 |
| D | `network-test.sh` | 15 | 0 | 0 |
| E | `integration-test.sh` | 7 | 0 | 0 |
| F | `icmp-test.sh` | 16 | 0 | 0 |

合計 **73 PASS / 0 FAIL / 0 BLOCKED**（旧環境の個別実行と同数）。

- Phase B はUIDマッピング変更後も同一イメージIDで再ビルド・利用可能。
  フレッシュリビルドバイナリでも 7/7 PASS、smoke 13/13、integration 7/7 を再確認。
- Phase F では pasta / slirp4netns 両backend・許可範囲で実Echo Reply、
  不許可範囲で permission denied を再確認（Alpine較正つき）。

### run-all.sh 通し実行（新環境）

`bash tests/oci/run-all.sh` を通しで完了: **全6フェーズ exit=0、OVERALL PASS**
（旧環境で未完了だった最大の未検証事項を解消）。

two-client競合の再発確認: 個別E、run-all通し、integration繰り返し3回、
フレッシュバイナリでのintegration の計**6回連続で `oci_client/two-client` PASS**。
旧環境初回通し時の1回FAIL（セッション登録前の送信競合）は再発せず、
ハーネスの再送リトライ修正が有効であることを確認した。製品側の欠陥ではない。

試験後の残存リソース: 製品コンテナ・試験ネットワークは全て除去され、
既定ネットワーク `podman` のみが残存。ホストのsysctl・ルーティング・
ファイアウォール・既存サービス（メールサーバー）は変更していない。

### 全回帰試験・静的リンク検証（新環境）

| 項目 | 結果 |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo test --locked`（`--test-threads=1`、`RUST_TEST_THREADS=1`） | **325 passed / 0 failed**（BLOCKED出力なし） |
| `cargo test --locked --target x86_64-unknown-linux-musl`（直列） | **325 passed / 0 failed** |
| `cargo test --features fault-injection --test fault_injection`（直列） | **9 passed / 0 failed** |
| フレッシュ musl バイナリ `phase0-selftest` / `phase1-poc` | 11/11・3/3 PASS（ICMPv4ソケット生成も成功） |
| 静的リンク（`readelf`/`file`/`ldd`） | PT_INTERPなし・DT_NEEDEDなし・static-pie |

既知の残課題（OCI基盤の完成判定には影響しないが、成功扱いしない）:

- `cargo clippy --locked --all-targets -- -D warnings`（default /
  fault-injection共通に4件FAIL）: `src/usernet.rs` の
  `unnecessary_cast`（158行）、`manual_is_multiple_of`（478行）、
  `too_many_arguments`（697行 `tcp_relay` 9/7、913行 `udp_relay` 11/7）。
  Phase 6b gateway追加由来の既存lintであり、本作業では製品コード無変更の
  方針に従い未修正。Phase 7a-3c で対処する。
  → **追記（2026-12-12、Phase 7a-3c着手時に修正済み）**: 製品側は同値修正
  2件＋既存様式の許可2件、テスト側は同値のlint修正を実施し、両構成で
  clippy クリーン化。影響範囲テスト直列PASS。フレッシュリビルド
  SHA-256 `fc0980afc16c37562f812b4038393a0020ad1b6cfd702fd8098fadd32339e809`。
  資源直接計測（アイドル）: RSS 6,244 kB / threads 7 / FD 10。
- 既定並行度の `cargo test` では `tests/gateway_invalid_pkt.rs` が
  プロセスID由来の同一作業ディレクトリ競合で1件FAILする
  （`create dir: File exists`）。確立手順どおり直列実行ではPASS。
  テストハーネス側の制約として記録する（製品欠陥ではない）。

### 完成判定（新環境）

rootless OCI試験基盤は完成と判定する: 個別73件PASS、run-all通し実行完了、
two-client競合の再発なし、フレッシュリビルドでのsmoke/integration再確認、
全回帰（host/musl各325件＋fault-injection 9件）PASS。

未検証・BLOCKED・NOT RUN は従来どおり（Windows実機、OCI内sstpc+pppd、
Kubernetes実クラスタ、init existingモードOCI、証明書ホットリロード長期OCI）。
次工程は旧Handoff記載の Phase 7a-3c（資源直接計測・長時間運転・
TLS運用品質残修正、上記clippy残件を含む）。

---

## Phase 7a-3c 実施記録（2026-12-13、新環境）

前提作業（push・ハーネス修正）は別コミットで完了。以下はその後の実測。

### テストハーネス並行競合の解消

作業ディレクトリ名に一意性が無かった5ファイル
（`gateway_invalid_pkt` / `idle_long` / `gateway_windows_syn` /
`gateway_stress` / `stability`）へ確立済みパターン
（`AtomicU64`カウンタ＋PID）を適用。修正後、既定並行度の
`cargo test`（host / musl）で全スイートPASS（下記）。

### 全回帰（clippy修正後・並行実行）

| 項目 | 結果 |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --locked --all-targets -- -D warnings`（default / fault-injection） | 両構成 PASS |
| `cargo test --locked`（既定並行、`CARGO_BUILD_JOBS=3`） | **325 passed / 0 failed** |
| `cargo test --locked --target x86_64-unknown-linux-musl`（既定並行） | **325 passed / 0 failed** |
| fault-injection（直列） | **9 passed** |
| musl release 再ビルド | SHA-256 `fc0980afc16c37562f812b4038393a0020ad1b6cfd702fd8098fadd32339e809`（7,504,384 bytes、`readelf`でPT_INTERP/DT_NEEDEDなし、`ldd` statically linked、phase0 11/11・phase1 3/3） |
| OCI `run-all.sh` 通し（再実行） | 全フェーズ exit=0（A15/B7/C13/D15/E7/F16） |

### スループット測定（`tests/phase7_measure.rs`、ignored・手動実行）

| 経路 | 方法 | 実測 |
|---|---|---|
| 外部TCP中継（VPN→OS echo） | 16 MiB、1,200Bセグメント×32窓、即時ACK | 621.9 s / **0.027 MiB/s**（再現性あり。スクリプトクライアントのACK往復・遅延が律速） |
| ゲートウェイ内TCP（既存 `stability`） | 100 MiB bidirectional、512B ping-pong | 120.5 s / **約0.83 MiB/s** |
| 外部UDP中継 | 2,000 datagrams×1,200B（50件バッチ） | 受信2,000/2,000、2.06 s / **973 datagrams/s・1.11 MiB/s**（損失なし） |

注記: TCP値はスクリプトクライアント方式の測定であり、実Windowsクライアントの
スループットを代表しない。バッファ最適化候補は `docs/PERFORMANCE_CANDIDATES.md` 参照。

### 同時接続数別 資源計測（外部serve実プロセス、`hold_sessions`使用）

musl静的バイナリのserveプロセスを `/proc` で直接計測（8ユーザー生成config）:

| 状態 | VmRSS | Threads | FDs |
|---|---:|---:|---:|
| アイドル（接続なし） | 6,248 kB | 7 | 10 |
| 8セッション接続中 | 8,480 kB（+2,232 kB ≒ +279 kB/セッション） | 7（不変） | 18（+8 = セッション毎1本の受付ソケット） |
| 全切断後 | 7,832 kB（アロケータ保持分を含む） | 7 | **10（ベースラインへ完全回収）** |

切断後の再接続では割当IP（alice .100 / user2 .101）が再利用され、
SIGINTで正常終了（exit 0）を確認。FD・IP・セッションのリークなし。

### TLS運用品質（T31コンテナ相当）

`tests/oci/tls-reload-test.sh`（Phase G）を新設し実行: **7 PASS / 0 FAIL**。
scratch・非root・全Cap剥奪・読取専用マウントのコンテナで、ホスト側から
PEMペアを rename 置換すると再起動なしに新規TLS接続が新証明書（フィンガープリント一致）
を使用し、コンテナPID不変を確認。初回実行では置換ファイルの所有者により
新鍵が読めず旧世代が維持された（製品のfail-safeが正常動作）が、所有権を
揃えた再実行でPASS。実Kubernetesクラスタは引き続きBLOCKED。
T27〜T30はネイティブ試験でPASS済み（`docs/TEST_MATRIX.md` 参照）。

### 24時間Soakの準備

- 既存ci: `.github/workflows/soak.yml`（Self-hosted `sstp-soak`、4×360分ステップ、24h）
- 新規ローカル版: `tests/soak-local.sh`。開発作業と独立に `nohup` で起動でき、
  serveは `systemd-run --user`（MemoryMax=512M / CPUQuota=25% / Nice=19、フォールバック時はnice+nohup）で
  メールサーバー共存ホストへの影響を抑える。150秒スモーク実行PASS
  （5サイクル、TLS probe全成功、各サンプルでFD=10へ回帰・RSS安定、unit自動回収）。
- 24時間の実績は未取得（PASSとしない）。実行手順はスクリプト冒頭参照。
