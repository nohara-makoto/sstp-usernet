# R42 unit33: trusted internal SOCKS5 CONNECT entry (review 8172298798)

- Review: dot-review:v1 `8172298798` (report `8172275024`, unit32 accepted, unit33 requested)
- 範囲: unit33 only. 承認済み追加仕様 `docs/v0.2/OCI_LOCAL_SOCKS5.md`（pin `87590c3c7ee01b6759df81a6ddb8093be25b9866` の docs/V0_2_0_OCI_LOCAL_SOCKS5.md をバイト一致で取り込み、sha256 a8db4467739e2822f3b7e5d96d4e00b4ff0ebec769eba185891f28b4cbc6da0b / 59行）のCONNECT部品まで。待受・実OCI・UDP ASSOCIATE・実SSTP/PPP/WSTP/VXLAN配線は未実施（LOC-01/02/03/04/05/06/09 NOT RUN、LOC-07/08 は一部）。
- 開始: worktree `/home/makoto/wstp-work/repo-r41`、branch `fix/r41-abnormal-close-reconnect`、HEAD `b9f7dac`（unit32 完了・push済み・clean）。コード commit `0bd8e83`。doc commit は実施後。
- 使用モデル: upstage/solar-mini-4-5:free（無料モデルのみ）。
- 外部接続/実NIC/TUN/VTEP/実NAT/実SSTP/PPP/負荷/実OCIは新規なし。新規依存/ソケット/権限/ホスト設定/sysctl/FW/認証/暗号/ACL/既定値の変更なし。PR #1/merge/tag/release/public化に非接触。

## 1. 実装

- `wstp/src/socks5.rs`（既存client frontの最小リファクタ、挙動不変）:
  - `Socks5Target { addr, port }`（宛先型）と `Socks5Request { Connect, UdpAssociate, Unsupported(u8), BadAddress }` を追加。`read_greeting`（VER/NMETHODS/METHODS、0x00/0xFF応答）と `read_request`（CONNECT/UDP ASSOCIATE のヘッダ+ATYP/address/port。非対応CMDは Unsupported、非対応ATYPは BadAddress を値で返し、VER/RSV不正とフレーミング/期限は Err）を公開部品として抽出。
  - `handle_socks5_conn` は同じ順序・同じ応答コード（0x07/0x08/0x00）でこれらを呼ぶだけに変更。UDP ASSOCIATE の従来経路（`handle_udp_associate`）は変更なし。`reply`/`read_exact_deadline` はジェネリック化（バイト列・挙動は同一）。
  - 目的: 既存パーサ/宛先型/応答/期限を、post-auth の内部入口から再利用できるようにする。client front の正常/拒否/UDP/切断回帰は維持。
- `src/socks5_internal.rs`（新規、cfg `wstp`、product component）:
  - `InternalSocks5Config { bridge, allowed, binding, policy, handshake_timeout, connect_timeout, relay_limits }` と `handle_internal_connect(app, config)`。
  - 流れ: 既存 `read_greeting`/`read_request` → CONNECT のみ受理（UDP ASSOCIATE/その他CMDは 0x07、BadAddress は 0x08）→ 宛先が明示IPv4で `allowed` と完全一致する場合のみ進む（DNS解決なし、代替宛先なし）→ `ResolverContext`（policy/binding/session/principal/authz/deadline/cancel）を構築し、既存 `InternalFlowResolver`（bridge の spawn 時 `ReservationBinding` と binding の照合、既存 `EgressPolicy::is_allowed` 再利用）を通して `connect_egress_with_internal(..., gateway: None, ...)` を1本だけ呼ぶ → 内部接続確立後に 0x00 を返答 → 既存 `relay_bidirectional`（EOFを両方向へ伝播）で中継。
  - 拒否は 0x02（PermissionDenied/未宣言/不一致/policy deny）または 0x01（内部接続失敗）で、フローを開かずに戻る。`gateway: None` のため外部/ホストソケットへのフォールバックは存在しない。listen/新規ソケット/新規TCP stack/コピーキュー/新規認可経路はなし。
  - post-auth 契約: 呼び出し側が認可済み主体・正当に所有する bridge・一致する binding を渡す前提。認証は行わない。binding 不一致は resolver が 0x02 で拒否（fail closed）。`serve` の `internal_resolver` は `None` のまま（実配線なし）。
- `src/tcp_bridge.rs`（test only）: unit33 fixture 2件（下記）。既存 client front 回帰は `wstp/tests/socks5_relay.rs` 3/3 で確認。

## 2. 対象試験（実コマンド、env.sh、toolchain 1.100.1、host debug、コード commit `0bd8e83`）

| 試験 | 実測 |
| --- | --- |
| `cargo test --locked -p sstp-usernet --lib unit33` ×3 | 2 passed / 0 failed / 292 filtered、2.31s（3/3 安定） |
| `cargo test --locked -p sstp-usernet --lib` | 292 passed / 0 failed / 2 ignored（既存290 + unit33 の2） |
| `cargo test --locked -p wstp-experimental --test socks5_relay`（client front 回帰） | 3 passed / 0 failed（normal echo/half-close, denied target, abrupt disconnect reclaim） |
| `cargo test --locked -p wstp-experimental --test gateway_relay` | 7 passed / 0 failed |
| `cargo clippy --locked --all-targets -- -D warnings` | exit 0、警告なし |
| `cargo fmt --all -- --check` | clean |
| `cargo check --locked -p sstp-usernet --no-default-features` | exit 0（wstp限定部品は除去、警告なし） |

fixture（ローカルメモリ端末、外部I/Oなし、既存2端末 A=bridge owner / B=passive echo、12345）:

- `unit33_internal_socks5_connect_roundtrip_and_release`: 実SOCKS5 greeting(CONNECT/no-auth) → 0x00（内部接続確立後のみ）→ 22バイト往復バイト一致 → client half-close で entry が `Ok` 終了 → bridge shutdown で A の登録/IPAM解放、B の input/output/accept/echo が `NormalExited`、B の登録/IPAM解放。
- `unit33_internal_socks5_rejects_undeclared_udp_and_bad_binding`: 1) 宣言済みアドレス/ポートで内部接続失敗 → 0x01（0x00を先に返さない）、2) domain ATYP → 0x02（解決しない）、3) UDP ASSOCIATE → 0x07、4) BIND(0x02) → 0x07、5) binding の reservation id 不一致 → 0x02（フロー前）、6) policy deny → 0x02（フロー前）。最後に A の通常解放と IPAM 解放を確認。
- 両fixtureとも principal/session/authz はテスト専用で、実WSTP認証/実serve配線の合格ではない。

## 3. 未達/未測定（PASSに含めない）

- LOC-01〜09 の実測: 待受/明示有効/非特権/loopback限定（LOC-01）、実SSTP/PPP（LOC-02）、WSTP/TUN（LOC-03）、固定VXLAN対向先（LOC-04）、同一入口の複数CONNECT（LOC-05）、UDP ASSOCIATE（LOC-06）、OCI内実行（LOC-09）は NOT RUN。LOC-07 は既存 policy/binding 再利用と拒否のfixture確認まで（仮想GW公開・外部迂回なしの全体確認は未実施）。LOC-08 は1接続の通常終了と解放まで（入口全体の停止時回収は待受がないため未試験）。
- 実 `serve` の `internal_resolver` 配線（`None` のまま）、実WSTP inner-TLS/relay配線、実SSTP/PPP/認証/ACL/実ネットワーク/TUN/VTEP/負荷/異常系/fuzz/musl再ビルド/full workspace反復は未実施。
- 入口は1接続単位。複数CONNECTの同時/独立、UDP ASSOCIATE、BIND/新規着信は対象外・未実装。
- `relay_bidirectional`（half-close版ではない）を使用: 既存の half-close 版は先行EOFで上流writeを止めないため、メモリfixtureで正常終了しない（実測: 10sで未完了、40sでも `Err`）。CONNECTの双方向EOF伝播には通常版を選んだ。half-close厳密再現が必要な場合は別途判断。
- 秘密/PEM/NTハッシュ/認証情報/生ログ全文は含まない。

## 4. 設計の更新と unit34（review 8171712526 / 8172298798 対応）

- **API差し替え**: 指摘（binding/principal の所有、複数CONNECT）に伴い、
  `src/socks5_internal.rs` を `InternalSocks5Entry`（bridge Arc / 宣言済み
  IPv4宛先 `allowed` / `LocalPrincipal` / `SessionBinding` / `EgressPolicy` /
  タイムアウト / `RelayLimits` / active・peak フロー数）を1つ持つ owner ベース
  コンポーネントに差し替え。`InternalSocks5Config` と
  `handle_internal_connect` は削除。
  - 同一 entry で複数 CONNECT を並行処理可（フローごとに独立した内部フローと relay）。
  - principal 不一致は resolver 前に 0x02（fail closed）。binding の
    reservation id/generation 不一致は resolver 経由で 0x02（fixture で確認）。
  - `shutdown()` は entry を消費し、bridge Arc の唯一の所有者のときだけ
    bridge を shutdown（登録/IPAM 解放は既存経路）。Clones が残れば Err。
  - greeting で no-auth 非対応は 0xFF を返して close し、リクエストを読まない
    （client front の既存契約と一致）。回帰テストを追加。
- `wstp/src/socks5.rs`: `Socks5Target` に ATYP を追加、
  `read_greeting` が `GreetingOutcome`（Selected/Rejected）を返すよう変更。
  client front の応答コード/UDP ASSOCIATE 経路/正常系は不変。
- unit33 の rejection ケースを 8 件に拡張（+7 greeting 拒否: 0xFF かつ CONNECT 未処理で close、+8 非対応 ATYP 0x08）。
- unit34 追加（`unit34_internal_socks5_entry_multi_flow_and_owner_shutdown`）:
  同一 entry で 2 本の CONNECT を同時実行 → 両方 0x00、peak 2、フロー間で
  バイト独立。1 本の正常終了後も他方が新ペイロードで継続（shared reservation
  生存）、active 2→1→0、entry.shutdown() で A/B の登録と IPAM 解放、B の
  input/output/accept/echo が NormalExited。
- 測定（コード commit `df4250d` / parser commit `77c3212`、branch
  `fix/r41-abnormal-close-reconnect`、push済み）:
  - `cargo test --locked -p sstp-usernet --lib`: 293 passed / 0 failed / 2 ignored
    （perf bench。unit33/34 追加前は 290）
  - `cargo test --locked -p wstp-experimental --test socks5_relay`: 4/4
    （新規 rejection 回帰 + 既存 3）
  - `cargo clippy --locked --all-targets -- -D warnings`: exit 0（trusted
    constructor の引数数だけスコープ付き allow）
  - `cargo fmt --all -- --check`: clean
  - `cargo check --locked -p sstp-usernet --no-default-features`: exit 0
- 設計・限界: entry は listener ではない（呼び出し側が accept 済みの stream を渡す）。
  実 `serve` の `internal_resolver` 配線（None のまま）、実WSTP/PPP の
  発行・寿命/bridge 所有契約は未実装。`LocalPrincipal`/`SessionBinding` は
  信頼入力で、コンポーネントは発行も独立認可も主張しない（`docs/u3/U23_...md` 参照）。
  待受/実OCI/UDP ASSOCIATE/実SSTP・PPP・WSTP・VXLAN/負荷/fuzz/musl 再ビルドは
  未実施・PASSに含めない。既存の未解決項目は不変。