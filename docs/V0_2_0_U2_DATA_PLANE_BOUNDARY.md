# U2 第1単位 — PPP形式 ⇔ 一般IPv4表現の境界変換部品

- review: 8125230185 (dot-review report=8125210595 への CONTINUE)
- 対象: branch `fix/r41-abnormal-close-reconnect`、HEAD は本ファイルと同一コミット
- 前提: U1 第1・第2単位 (docs/V0_2_0_U1_ENTRY_META.md, docs/V0_2_0_U1_IP_REUSE_LIFECYCLE.md)
- 本単位の位置づけ: **変換部品のみ**。実コネクター統合（WSTP/SOCKS5 入口の接続受入・
  仮想IP割当の実行）は本単位に含まない。外部に接続できる入口は作っていない。

## 0. 証跡訂正（review 8125230185 指示）

`docs/V0_2_0_U1_IP_REUSE_LIFECYCLE.md` 第2節項3の「checksum ok を個別 assert」は
実際の fixture に checksum 検証 assert が存在しなかったため、確認済みの範囲
（dst・payload・有限期限2秒）に限定して訂正した（本コミットに含む）。
U0 survey (docs/V0_2_0_U0_SURVEY.md) の checksum ok 記載は
`tests/router_integration.rs` の明示 `assert!(ip.verify_checksum())` /
`assert!(ic.verify_checksum())`（:461/:469 ほか5箇所）に裏付けられるため訂正不要。

## 1. 既存同等機能の確認（重複実装の排除）

着手前の全数確認（`grep -n "pub fn\|fn ppp\|fn split" src/*.rs`）:

| 既存部品 | 範囲 | 判定 |
| --- | --- | --- |
| `ppp::split()` (src/ppp.rs:30) | 唯一のフレーム解析。ACFC 未交渉時の `0xFF 0x03` プレフィックス対応込み | **再利用**（新部品の内部から呼ぶ） |
| `serve.rs:1843 fn ppp()` (private) | プロトコル番号+payload のフレーム組み立て（1行ロジック） | 公開ビルダなし → **新部品へ委譲して重複解消** |
| `router.rs` tests `fn ppp()` (private) | 同上（テスト用 `0x0021` 固定） | **新部品へ委譲** |
| IPv4 に限定した境界関数 | 存在しない（route() が split + `proto != 0x0021` 判定を直書き） | **新設** |

結論: 解析方向の土台は既存 `split()` を再利用し、組み立て方向は3箇所の重複実装を
1つの公開関数へ集約する。IPv4 狭域化 (`0x0021` 要求) のみが新規であり、
既存機能の再実装は行っていない。

## 2. 最小実装（製品コード変更は3ファイル・計約20行）

### 2.1 新部品 (src/ppp.rs)

- `pub fn build_frame(proto: u16, payload: &[u8]) -> Vec<u8>` — 正規の PPP フレーム
  ビルダ（Protocol フィールド + payload。Address/Control プレフィックスなし。
  IPv4 データは常に ACFC 交渉済みで動くため）。
- `pub fn split_ipv4(frame: &[u8]) -> Result<&[u8], String>` — `split()` に委譲し
  Protocol が `PROTO_IPV4` (0x0021) のときのみ IPv4 ペイロードスライスを返す。
  プレフィックス形式の受理は `split()` と同一（Phase 5 sstpc+pppd で発見された
  実ピア挙動の回帰を引き継ぐ）。

境界の明確化: 一般入口は**生 IPv4 バイト列**をルーターに渡し、ルーター配下の
配送チャネルは **PPP フレーム形式 (`0x0021 + IPv4`)** を期待する。両方向の変換が
この2関数に集約される。

### 2.2 既存経路の再利用への接続（挙動等価・差分最小）

- `src/router.rs::route()`: `split()` + `proto != 0x0021` 手書き判定 (6行) を
  `split_ipv4()` 呼び出し (4行) に置換。`Err` は従来どおり `Route::Dropped`。
  判定順序・受理条件の変化なし（非 0x0021 も短縮フレームも同一に Dropped）。
- `src/serve.rs::ppp()` (private helper): 本体を `crate::ppp::build_frame` への
  委譲に置換。呼び出し元 (LCP/IPCP/CHAP/PAP/IPv4 送出箇所) は無変更。
- `src/router.rs` tests の `fn ppp()`: `build_frame(PROTO_IPV4, ip)` への委譲に置換。

## 3. 単体fixture（メモリ内・固定データ・通常系のみ）

`ppp::tests::ipv4_boundary_roundtrip_fixed_vector` — 固定 IPv4 データグラム
(20Bヘッダ+8B、28バイト) で (a) wrap の長さ (`ip.len()+2`) と Protocol フィールド
バイト一致 (`0x00 0x21`) と payload バイト一致、(b) unwrap の長さ・バイト一致、
(c) 双方向ラウンドトリップのバイト完全一致、を個別 assert。

`ppp::tests::ipv4_boundary_accepts_address_control_prefix_form` — `0xFF 0x03`
プレフィックス付き通常形式が `split()` と同一に unwrap され、元データとバイト一致。
いずれも異常入力・詐称入力を含まない。

**固定ベクタの位置づけ (review 8125499151 指示により明記)**: 上記 fixture が使う
28バイトの固定データは **境界変換用のバイト列** である。IPv4 ヘッダの
checksum・長さ・その他のフィールドの妥当性や、実通信上の有効性は本 fixture では
検証しておらず、検証済みとも主張しない (検証するのは wrap/unwrap の長さとバイト
一致のみ)。実通信として有効な IPv4 の検査は既存の route()/router_integration 回帰
(new_checked/checksum/MTU 等) が別途担う。

## 4. 実測（env.sh 適用、toolchain 1.100.1）

| 試験 | 実測 |
| --- | --- |
| 新規2 fixture (`cargo test --locked -p sstp-usernet --lib -- ppp::tests::ipv4_boundary`、3回連続) | **3/3 PASS**（各回 2 passed; 0 failed、0.00s、exit 0） |
| `cargo test --locked -p sstp-usernet --lib`（全体） | **208 passed / 0 failed / 2 ignored**（11.83s、exit 0。前回 206 から +2） |
| `cargo test --locked -p sstp-usernet --test router_integration`（実TLS/SSTP/PPP 回帰・route() 再配線後・1回） | **1/1 PASS**（0.72s、exit 0） |
| `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` | exit 0 |
| `rustfmt --edition 2021 --check src/ppp.rs src/serve.rs src/router.rs` | clean |
| `cargo check --locked -p sstp-usernet --features fault-injection` | exit 0（check のみ。試験実行は本ラウンド指示対象外） |

router_integration は route() の再配線後の実 PPP 経路（実TLS/SSTP/PPP、
MS-CHAPv2 認証・IPCPによる実IP割当・内部 IPv4 転送）を通した回帰であり、
変換部品が実経路を変更していないことの通常系確認。ただし本ラウンド指示により
異常系含有テストは実施していない。

## 5. 設計メモ — IPAM と将来入口の所有者・認可・割当契約（整理のみ、コード変更なし）

- **一意性・解放管理の再利用方針**: 生きた経路は `Router::register` の重複IP拒否と
  `Registration` guard drop による解放（U1 第2単位で通常系実測済み）、および
  `SessionGate` の世代照合。共有モデルとして `src/ipam.rs`（固定/動的割当、
  per-user 1セッション、per-IP 所有権と世代、再利用、flow-generation 検査）が
  既に定義済みで「SSTP/WSTP/U3/U4 共通」と明言されるが、実データ経路への接続は
  次段階（実装ではない）。新入口もこの一意性・解放・世代の既存機構を共有し、
  入口固有の割当簿は作らない。
- **将来入口（WSTP 等）の所有者・認可・割当契約（未実装・設計判断待ち）**:
  - 所有者 (`EntryMeta::owner`) は既存の認証済みセッション情報のみを元にする
    （U1 第1単位と同一規則。新しい信頼源は作らない）。
  - 認可は入口種別によらず既存の `UsersFile` 実効値 (`enabled && !disabled`) と
    `sstp_authorized` 相当の fail-closed 判定を適用。本メモは既存の安全境界・
    既定設定を一切変更しない。
  - 割当契約: 仮想IPは既存 IPAM/プールから割当、解放済みIPの再利用は U1 第2単位の
    実測どおり同一 `register` 機構で行う。入口間での IP 排他は既存の重複拒否に一元化。
  - **未解決（review での採否待ち）**: WSTP セッションへの仮想IP割当方法
    （PPP 動的プールとの共有可否）、`EntryKind` 新種別の追加タイミング。

## 6. 未達・未測定（完了扱いしない）

- U2 全体としては**第1単位（境界変換部品）のみ完了**。実コネクター統合
  （WSTP/SOCKS5 入口の実装・接続受入・外部公開）は未着手。変換部品は現時点で
  一般入口から使用されていない（PPP 経路のみが実使用）。
- U1 残要件（禁止宛先拒否2端末fixture、旧セッション応答破棄）、U3/U5、内部 L2
  （U4、必須要件）は不変・未着手。
- `split_ipv4` の非 0x0021 拒否・短縮フレーム拒否の個別 fixture、fault-injection
  試験実行、fuzz は本ラウンド指示対象外（正常系のみ）のため未実施。
- 依存込み clippy (`--all-targets` 相当なし) の既知の依存側既存失敗
  （wstp-experimental type_complexity）は不変。R42 standing NOT PASS 項目は不変。
- 実測はローカル隔離環境のみ。正式GO・master merge・tag・release は別承認。

## 7. 次の通常候補（指示あれば）

1. U2 第2単位: 将来入口が生 IPv4 を `route()` 系境界へ渡すための受信側の形状確定
   （または `Router` への生 IPv4 受入口の最小追加）— 設計判断は review 待ち。
2. U1 残要件の通常系 fixture（禁止宛先・旧応答破棄の通常手順観測）。

---

# U2 第2単位 — 一般IPv4表現とPPP表現の同一内部データ契約 (review 8126954446)

- 対象: dot-review report=8126936464 への CONTINUE 8126954446。第1単位（§1〜§6）を引き継ぐ。
- 実コネクター統合（WSTP/SOCKS5 入口の実装・接続受入）は本単位に含まない。
  外部に接続できる入口は作っていない。認証・所有権・アドレス割当・ACL・検証・
  既定動作は一切変更していない。

## 8. 実装（既存部品の再利用のみ、新規検証なし）

1. **`Router::route_ipv4(from_sid, ip_packet)`** (`src/router.rs`): 一般
   （非PPP）表現の生 IPv4 データグラムを正規ビルダ `ppp::build_frame(
   PROTO_IPV4, …)` でフレーム化し、既存の単一検証経路 `route()` へ完全委譲
   する最小の受入口（約3行）。検証・分類・配送チャネルはすべて `route()`
   既存のものをそのまま使い、新規チェックも迂回もない。**実使用経路はまだ
   存在しない**（現存する実入口は PPP のみ。U2実コネクター統合は未測定のまま）。
2. **`Router::deliver()` の組立の集約**: 旧来のインライン `0x0021 || packet`
   構築を `ppp::build_frame(PROTO_IPV4, …)` へ置換（バイト完全同一。
   §2.1「両方向の変換を2関数に集約」の残っていた配送方向の未集約を解消）。
   挙動変更なし（同一バイト列の生成方法の変更のみ）。

## 9. fixture（メモリ内・固定データ・通常系のみ・2件、`src/router.rs` tests）

1. `u2_general_ipv4_entry_same_contract_as_ppp_form` — 同一の通常 IPv4/UDP
   パケットを (a) PPP表現 (`route()`) と (b) 一般表現 (`route_ipv4()`) の
   両方で送信: 両者とも `Route::Internal`、Bが受領するフレームは**互いにバイト
   完全一致**。配送フレームは PPP 形式 (`0x00 0x21` prefix)、内側 IPv4 は
   checksum有効・TTL 63 (転送減算)・payload バイト一致。逆方向 (B→A) も一般表現で
   通常交換し、重複なし (両チャネル排空)。外部宛て (8.8.8.8) の通常分類でも
   `Route::External { ipv4 }` が**両表現で同一の生 IPv4 バイト列**を運ぶことを
   確認（`route()` は分類のみでソケットを作らない）。
2. `u2_general_ipv4_entry_normal_termination` — 両表現で同一セッションから
   通常交換2件 → 両端末の通常解放 (RAII) → 登録表・IP束縛消滅 → 解放後は
   両表現とも `Route::Dropped` (unknown session)、残留フレームなし。

## 10. 実測（env.sh 適用、toolchain 1.100.1、host debug ビルド）

| 試験 | 実測 |
| --- | --- |
| 新規2 fixture 3回連続 (`cargo test --locked -p sstp-usernet --lib -- router::tests::u2_`) | **各回 2/2 PASS**（2 passed; 0 failed; 0 ignored; 223 filtered out、0.00s、exit 0。3回とも同一結果） |
| `cargo test --locked -p sstp-usernet --test router_integration`（実TLS/SSTP/PPP回帰・`deliver()` 再利用後の実PPP経路・1回） | **1/1 PASS**（0.72s、exit 0） |
| `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` | exit 0 |
| `rustfmt --edition 2021 --check src/router.rs` | clean（本コミットで適用整形済み） |

`router_integration` は `deliver()` のバイト等価な組立再利用が実PPP経路の
通常動作を変えていないことの確認（変更された共有経路に対する選択実行であり、
包括的な再試験ではない）。review指示により、全lib・fault-injection・fuzz・
異常入力は本ラウンド対象外。全libは現225テスト（223 filtered out + 2 selected）。

## 11. U0〜U4 部分成果の通常リリースビルド確認 (review追加指示)

- コマンド: `cargo build --locked --release -p sstp-usernet`（env.sh 適用、
  host target）→ **exit 0**（2m31s）。
- 成果物: `/home/makoto/wstp-work/builds/target/release/sstp-usernet`、
  12,919,192 バイト、ELF 64-bit x86-64 (host PIE、動的リンク)。
- SHA-256: `1a88cd899e0f859adaaee3c741278208b9e7c57a6b8240965c9bb4a437dd7107`
- 保全: `/home/makoto/wstp-work/builds/artifacts/u0-u4-snapshot-20261228/sstp-usernet`
  にコピーし SHA-256 一致を確認（コピー先ハッシュ同一）。本スナップショットは
  U0〜U4部分成果（内部L2モデル・境界部品・route_ipv4 受入口を含む）を含む最初の
  リリースビルドであり、過去の wstp-r40-9 等の成果物とは名前・SHA-256・対象
  コミットで区別される。musl完全静的リンク (PT_INTERP/DT_NEEDED 検査) は
  正式検証条件のまま本ラウンドは未実施（通常リリースビルドのコンパイル確認のみ）。
- 版番号・既定設定は不変 (v0.1.0、Cargo.toml 無変更)。

## 12. 未達・未測定（完了扱いにしない）

- `route_ipv4` を呼ぶ実使用経路は存在しない。U2実コネクター統合（WSTP/SOCKS5
  入口の実装・接続受入・外部公開）は未着手・未測定のまま。
- 本ラウンドは host 通常リリースビルドのコンパイル確認のみ。musl静的リンク検査
  (10.2)、OCI、Windows実機は未実施。
- U1残要件（禁止宛先2端末fixture・旧応答破棄）、U3/U5 NOT RUN、U4実統合
  （実VXLAN対向・VNI境界・ARP実機相互運用）は不変。
- 依存込みclippyの依存側既存失敗 (wstp-experimental type_complexity)、R42
  standing NOT PASS（クライアント起点正常EOF両transport、no-Yamux 64MiB終端
  SHA不一致、Yamux分離、fuzz_smoke E0433）は不変。
- 実測は所有者管理のローカル隔離環境のみ。正式GO・master merge・tag・release
  は別承認待ち。

---

# U2 第3単位 — 共通IPv4データ表現の通常有効パケットによる往復fixture (review 8133215694)

- 対象: dot-review `STATUS: CONTINUE` 8133215694（report=8133195697、U4第6単位の報告）を消費。最新commentかつ以降のhermes-reportなし・HOLDなしを確認済み。branch `fix/r41-abnormal-close-reconnect`。
- 指示の要点: U2の共通IPv4データ表現の証拠を固定バイト列から**普通の有効なIPv4パケット**の通常利用fixtureへ進める。既存のパケット生成/解析ライブラリ、PPP形式変換、既存メモリ内Router契約を再利用し、登録済み試験端末2個のメモリ内正常な往復でIPv4ヘッダとペイロードの同一性・チェックサム・受信・通常解放を明示して確認する。既存U2 fixture/部品を活用し、必要な最小限の通常fixtureを追加/修正。新たな受付経路・認証/所有者判断・パケット検証の実装変更・実ネットワーク送出・新規外部転送は不要。IPv4パケットとして実測した範囲とTCP/UDP/Echo実コネクター未測定を別記。U4/U2の残課題をrelease trackerへ正確に記録し、同じ調査/全ビルドの反復はしない。
- 使用モデル: 無料モデルのみ。外部対象/実NIC/TUN/VTEP/実NAT/実対向VTEPはなし。認証/暗号/検証/ACL/ホスト設定/権限の変更なし。PR #1・merge・tag・release・権限変更に非接触。

## 13.1 修正（U4第6単位の証跡2点、review 8133215694 指示）

- `src/l2.rs` fixture 1: 「学習ON/OFF対照」は両方とも `EthernetSwitch::new()` で自動observeするため対照にならない。ON/OFF検証の表現を撤回し、通常ユニキャスト契約の**明示的な期待値**（フレーム順 outcome = 2,3,3,2）と**ポート別の受信順・バイト一致**（port2=フレーム1,4／port3=フレーム2,3／port1=なし）で確認する形に修正。製品に学習OFF用の仕組みは追加しない。
- `src/l2.rs` fixture 2: 最初の受信を消費しないまま同じフレームを再送していた点を修正。各送受信で受信とinbox空を確認し、期限後は**別の通常payload**の新しいフレームを送り、その自身の受信と残り/重複なし（inbox解放）を確認。`hits` は登録ポートの**観測数**（配送成功数ではなく、観測が配送判定に先行するためdropでも増える）と文書訂正。
- コード（FdbTable/observe/expire/unregister/forward）のロジック変更なし（テスト/docのみ）。

## 13.2 実装（U2第3単位、テストのみ・製品コード変更なし）

`src/router.rs` のテストモジュールに追加（`#[cfg(test)]`、製品バイナリ/製品経路に含められない）:

1. `u2_common_ipv4_representation_valid_packet_round_trip` — 2個の登録済み試験端末（A=10.100.0.10, B=10.100.0.11、`router_ab()`、MRU 1400/1400、`SessionGate::ready_for_test`）のメモリ内往復。
   - 通常有効な IPv4/UDP データグラムを `ipv4_udp()`（既存の smoltcp wire ビルダ＋チェックサム計算）で構築し、`assert_valid_ipv4_udp()` で version/IHL/total length/addresses/TTL/protocol/IPv4 checksum/UDP length/UDP checksum/payload を**使用前に検証**（固定バイト列ではない）。
   - PPP境界: `ppp(&pkt)` の先頭2バイトが `0x0021`、`split_ipv4()` が同一バイト列を返す（往復バイト一致）。
   - A→B を PPP表現 (`route`) と一般表現 (`route_ipv4`) の両方で送信し、受信フレームを毎回 `recv_frame`（2秒期限）で消費して `assert_forwarded_udp` で確認: PPP形式、内側IPv4長=元の長さ、TTL 64→63、IPv4ヘッダはTTLとヘッダチェックサム以外の全バイトが元と一致、IPv4/UDPチェックサム有効、UDPペイロードバイト一致。両表現の配送フレームはバイト完全一致。
   - B→A も両表現で同様に確認（reply payload）。
   - 両チャネル排空（残留/重複なし）。
   - 通常解放: 両RAIIガードをdrop → `entry(1)/entry(2)` 消滅、両表現 `Route::Dropped`、解放後にフレームが現れない。
2. ヘルパ: `valid_udp_packet`（構築＋事前検証）、`assert_valid_ipv4_udp`（フィールド単位の事前検証）、`recv_frame`（有限期限の受信）、`assert_forwarded_udp`（TTL/チェックサム以外のヘッダ同一性＋ペイロード同一性＋転送後チェックサム）。

## 13.3 実測（実コマンド、env.sh 適用、host debug ビルド）

- `cargo test --locked -p sstp-usernet --lib u2_`: **3/3 PASS**（新規1 + 既存2、0 failed、228 filtered out、exit 0）
- `cargo test --locked -p sstp-usernet --lib l2_fdb`: **5/5 PASS**（訂正後のU4 fixture 1/2 を含む）
- `cargo clippy --locked -p sstp-usernet --lib --no-deps --tests`: exit 0
- `rustfmt --edition 2021 --check src/l2.rs src/router.rs`: clean（適用後）
- 新規 fixture は1回実行（同じ調査/全ビルドの反復は指示どおり行わない）。lib全量（231テスト）・fault-injection・fuzz・muslリリースビルドの再実行は本ラウンド対象外。
- 事前/事後容量: /home 空き 72 G 級（AGENTS §17 のしきい値内）。削除なし。

## 13.4 実測範囲と未測定（完了扱いにしない）

- 実測した範囲: **IPv4パケット（UDP）のメモリ内往復**と PPP<->一般IPv4 境界のバイト同一性、TTL/チェックサム更新、受信/通常解放。
- 未測定: TCP/UDP/Echo の**実コネクター**（netstack-smoltcp 上のTCP終端・UDPデータグラム・非特権Ping Socket）を経由した実通信、SSTP/PPP の実リンク、WSTP/SOCKS5 入口、VXLAN 実対向、負荷/スループット/メモリ。IPv4パケットレベルの正常性が実コネクターの正常性を意味しない。
- `route_ipv4` の実使用経路は依然として存在しない（テストのみ）。U2実コネクター統合は未着手・未測定。
- U1残要件（禁止宛先2端末fixture・旧応答破棄）、U3/U5 NOT RUN、U4実統合（実VXLAN対向/VNI境界/ARP実機）は不変。
- R42 standing NOT PASS（クライアント起点正常EOF両transport、no-Yamux 64MiB終端SHA不一致、Yamux分離、fuzz_smoke E0433）とSoak INTERRUPTED は不変。依存込みclippyの依存側既存失敗も不変（`--no-deps` でクリーン）。
- 実測は所有者管理のローカル隔離環境のみ。正式GO・master merge・tag・release・本番配備は別承認。

## 13.5 証跡

- `src/router.rs`（テストのみ: 新規 fixture 1件 + ヘルパ4つ）
- `src/l2.rs`（U4第6単位 fixture 1/2 の証跡修正＋docコメント）
- `docs/V0_2_0_U4_INTERNAL_L2.md` §13.3/§13.4/§13.6（証跡訂正の記録）
- `docs/V0_2_0_RELEASE_TRACKER.md`（U2/U4行の更新）
- 秘密情報・認証情報・生ログ全文は含めていない。

## 14. U2第4単位 (review 8133539586) — TCP / ICMP Echo のパケット表現（テストのみ）

review 8133539586 の独立指示（U2のUDP実測を再利用し、既存の通常テスト資産からTCPとEchoのパケット表現の確認状況を特定する／メモリ内の通常パケット表現テストに不足がある場合だけ既存APIで最小限の確認を追加（実リンクや新規受付経路なし）／IPv4パケットとして実測した範囲とTCP/UDP/Echo実コネクター未測定を別記／U4/U2の残課題を正確にrelease trackerへ記録し、同じ調査・全ビルドの反復は不要）に対応。作業branchのみ、無料モデル、通常メモリ内選択fixtureと通常の文書/コード保全のみ。新規外部転送、実NIC/TUN/VTEP/NAT、認証/暗号/検証/ACL変更、ホスト設定/権限変更、異常系/fuzz/脆弱性再現、公開/merge/tag/release は行っていない。

### 14.1 既存資産からの確認状況（着手前）

| 表現 | 既存の通常テスト | 判断 |
| --- | --- | --- |
| IPv4/UDP（クライアント→クライアント、PPP/一般IPv4両表現、TTL/チェックサム/ペイロード/受信/通常解放） | `u2_common_ipv4_representation_valid_packet_round_trip`（第3単位、review 8133215694） | 充足。再利用のみ |
| IPv4/TCP（クライアント→クライアント） | なし（`src/poc_phase1.rs` 等のPoCや他crateのTCPパケット利用はあるが、`router.rs` の通常2端末メモリ内表現テストは無い） | **不足** → 既存APIで最小限追加 |
| IPv4/ICMP Echo（クライアント→クライアント） | なし。`ipv4_icmp_echo` は `router_local_icmp_echo`（宛先＝サーバIP、ローカル応答）と不正codeのドロップのみ。クライアント間のEcho要求/Reply表現は無い | **不足** → 既存APIで最小限追加 |

### 14.2 実装（src/router.rs のテストのみ・製品コード変更なし）

- 新規 fixture `u2_common_ipv4_representation_tcp_and_echo_round_trip` 1件。
- ビルド/検証ヘルパ（既存の `ipv4_udp`/`valid_udp_packet`/`assert_forwarded_udp`/`recv_frame` と同じ方式、固定バイト列は使わない）: `ipv4_tcp`/`ipv4_echo`/`echo_reply_packet`（`TcpFields`/`EchoFields` はテスト専用パラメータ束）、`valid_tcp_packet`/`assert_valid_ipv4_tcp`/`assert_forwarded_tcp`、`valid_echo_packet`/`assert_valid_ipv4_echo`/`assert_forwarded_echo`。
- 内容: TCP は A→B の SYN（ペイロードなし）と PSH|ACK データ、B→A の ACK と PSH|ACK データを、PPP 形式と一般 IPv4 形式の両方で送受信し、TTL 64→63・IPv4 ヘッダは TTL とヘッダチェックサムのみ変化・TCP チェックサム有効・ポート/seq/ACK/フラグ/ペイロードの同一性を毎回確認し、両表現の配送フレームがバイト完全一致することを確認。Echo は A→B の Echo Request（identifier 0x1234 / sequence 7 / ペイロード）を両表現で送り、B 側の Fixture エンドポイントが同一 identifier/sequence/ペイロード・逆アドレスの Echo Reply を組み立てて返し、A 側で type/code/identifier/sequence/ペイロードと TTL/チェックサムを確認。両方向とも全受信を消費し、残留/重複なし、通常解放（エントリ消滅・両表現 Dropped・以後フレームなし）を確認。
- 変更なし: `route_ipv4`/`route`/`deliver`/FDB/配送/検証ロジック、既存UDP/Echo(ローカル)/TCP以外のテスト。`l2` の生成契約・fixture は別単位（U4 doc §14）。

### 14.3 実測（実コマンド、env.sh 適用、host debug ビルド）

- `cargo test --locked -p sstp-usernet --lib u2_`: **4 passed / 0 failed**（既存3 + 新規1、exit 0）
- `cargo test --locked -p sstp-usernet --lib l2_`: **20 passed / 0 failed**（既存18 + 第7単位2。U4 doc §14.4）
- `cargo test --locked -p sstp-usernet --lib`: **232 passed / 0 failed / 2 ignored**（ベースライン 229/0/2 から +3: U4第7単位2 + U2第4単位1）
- `cargo test --locked --workspace --lib`: sstp-usernet **232/0/2**、wstp-experimental **36/0/0**（exit 0）
- `cargo test --locked -p sstp-usernet --test router_integration`: **1/1 PASS**（0.71s、既存のTLS/SSTP/PPP回帰）
- `cargo clippy --locked -p sstp-usernet --lib --no-deps --tests`: exit 0（警告なし。初回の `too_many_arguments` はテスト専用フィールド束で解消）
- `rustfmt --edition 2021 --check src/l2.rs src/router.rs`: clean（適用後）
- `cargo build --locked --release --target x86_64-unknown-linux-musl`: exit 0、**13,049,232 B**、SHA-256 `caf00d069c9afea6f5a8888172aecc5545c9519b5eb1c1ecb186d9041c5d22bc`（製品コード変更なし＝テスト/doc のみのため 221b88b ビルドとビット同一。PT_INTERP 0 / DT_NEEDED 0、`--version` exit 0）。テストコードのリンクを意味しない。
- 事前/事後容量: /home 空き 72 G 級（AGENTS §17 のしきい値内）。削除なし。増分ビルドのみ。

### 14.4 実測範囲と未測定（完了扱いにしない）

- 実測した範囲: **IPv4 パケット（TCP と ICMP Echo を含む）のメモリ内往復**、PPP<->一般IPv4 境界のバイト同一性、TTL/チェックサム更新、ヘッダ/フラグ/識別子/ペイロードの同一性、毎回の受信、通常解放。UDP は第3単位（§13）で実測済み。
- 未測定: TCP/UDP/Echo の**実コネクター**（netstack-smoltcp 上の TCP 終端・UDP データグラム・非特権 Ping Socket）を経由した実通信、SSTP/PPP 実リンク、WSTP/SOCKS5 入口、VXLAN 実対向、負荷/スループット/メモリ。IPv4 パケットレベルの正常性が実コネクターの正常性を意味しない。
- `route_ipv4` の実使用経路は依然存在しない（テストのみ）。U2 実コネクター統合は未着手・未測定。
- U1残要件（禁止宛先2端末fixture・旧応答破棄）、U3/U5 NOT RUN（U5 はマトリクス整備のみ）、U4実統合（実VXLAN対向/VNI境界/ARP実機）、R42 standing NOT PASS（クライアント起点正常EOF両transport、no-Yamux 64MiB終端SHA不一致、Yamux分離、fuzz_smoke E0433）、Soak INTERRUPTED は不変。依存込みclippyの依存側既存失敗（wstp-experimental `type_complexity`）も不変（`--no-deps` でクリーン）。
- 実測は所有者管理のローカル隔離環境のみ。正式GO・master merge・tag・release・本番配備は別承認。

### 14.5 証跡

- `src/router.rs`（テストのみ: 新規 fixture 1件 + ヘルパ/フィールド束、`#[cfg(test)]`）
- `src/l2.rs`（U4第7単位: 生成契約2メソッド＋fixture 2件。doc は U4 doc §14）
- `docs/V0_2_0_U4_INTERNAL_L2.md` §14（U4第7単位の指示解釈/実装/fixture/実測/未達/訂正/証跡）
- `docs/V0_2_0_U5_ACCEPTANCE_MATRIX.md`（新規: モデル/既存実コネクター/未実装/立証範囲の別列）
- `docs/V0_2_0_RELEASE_TRACKER.md`（U2/U4 行と内部L2行の更新）
- 秘密情報・認証情報・生ログ全文は含めていない。正式release/merge/tagは別途承認。

# U2第5単位 (review 8142121352) — PPP/生IPv4の共通IPv4コアへの収束と実SSTP入口の接続（U2/U3）

review 8142121352 の指示（unit16 265950c の独立確認、U4のモデル拡張停止とU2/U3の独立部分先行、共通L3データパスへの最小リファクタリング、U3既存hookの未接続対応づけ、U4 lifecycle の未達メモ、無料モデル・既存branch commit/push・証拠保全・PR#1/merge/tag/release/public化なし）に対応。作業branchのみ、通常メモリ内/既存loopback fixture、文書/コード保全のみ。新規listener/権限/外部接続/認証/ACL/既定値変更、TUN/raw/特権、異常系/fuzz/負荷、実VTEP/実NIC/実NAT/実SSTPリンクは行っていない。

## 15.1 独立確認（unit16 265950c）

- `git fetch origin 265950cf711172fbd0fbc3b54eb571aa68aa23a8` で remote の commit を取得し、local HEAD と一致（同一 SHA）。
- `src/config.rs`: `ResolvedConfig.l2_lifecycle_spec` は `pub(crate)` の内部 Option。`Config` は deny_unknown_fields で該当セクションを持たず、resolve は `l2_lifecycle_spec: None`。grep 上の代入は resolve の None と `serve::run_on_managed` の `owner_for_run(cfg.l2_lifecycle_spec.clone())` のみで、TOML から設定される経路はない。fixture 1（`..._default_disabled_and_l3_config_does_not_create_it`）が `[network.vxlan] enabled` でも None/owner 無効を確認。
- `src/serve.rs`: `run_on_managed` が `owner_for_run` で1所有者を構築し `ServerHandle.l2` が保持。`shutdown`/`Drop` は supervisor 停止より先に `self.l2.close()`（各ポート detach → `remove_link`、`segments_remaining` 確認）。unit16 の diff と一致。
- `src/l2_lifecycle.rs`: `L2Lifecycle` は bridge と固定 role 表を1つ保持し、`boundary` は呼び出しごとにロールを選び直さず永続 role 表から `LinkBoundary` を構成。`close` は各ポート detach → `remove_link` → `segments_remaining` を報告し owner を消費。
- 本ラウンドの実測（変更後）: 新規 ACFC 収束 fixture 3回 1/1、`u2_` 5/5（1回）、full lib 256/0/2（1回）、workspace lib 256+36=292/0/2（1回）、gateway_relay 9/9（1回）、router_integration 1/1（1回）、clippy --lib --no-deps -D warnings exit 0、rustfmt clean、build OK。unit16 の報告値（5×3、255/0/2、291/0/2、9/9）は本ラウンドのテスト追加（+1）により 256/292 に置換。l2_lifecycle 5件×3 は本ラウンドでも再確認（各回5/5、計15 runs）。full-suite の三重実行/全target/再ビルド/muslは実施せず（musl 未再ビルド・未測定）。

## 15.2 実装（最小リファクタリング、製品コード2ファイル）

- `src/router.rs`: 既存 `route` の PPP split 後の検証/分類本体を private `route_ipv4_inner(&self, from_sid, ip_packet)` に抽出。`route` は `split_ipv4`（ACFC `0xFF 0x03` 対応）のみ行い core へ委譲。`route_ipv4` は `build_frame` による再wrap/再parse をやめ、core へ直接委譲。検証・分類・delivery・Route 値・ICMPエラー/TTL/チェックサム/MTU/ACL/VXLAN/NAT分岐は一切変更なし（コア本体は同一コード）。`route_ipv4` の doc を実使用（`serve::run_session`）に更新。
- `src/serve.rs`: `run_session` の PROTO_IPV4 分岐で、既に split 済みの `payload` を `router.route_ipv4(sid, payload)` に渡す（旧 `router.route(sid, &data)` の再parse/再wrapを廃止）。PPP ACFC/非IPv4制御フレーム（LCP等）は従来経路のまま。
- テスト追加（`src/router.rs` の `#[cfg(test)]` のみ）: `u2_ppp_acfc_and_raw_ipv4_same_contract` 1件。ACFC付きPPPと生IPv4が同一 Route/同一配送バイト（TTL 64→63、チェックサム有効、双方向、残留/重複なし、通常解放）を確認。
- 変更なし: router の検証順/ゲート/送信元/TTL/チェックサム/MTU/ACL/外部アクセス/セッション所有権/ICMP専用処理/非NATフォールバック、PPP ACFC、認証、既定値、listener/権限。

## 15.3 fixtureと実測（実コマンド、env.sh、toolchain 1.100.1、host debug）

- 新規 fixture 1件 ×3: 各回 1/1 PASS（3 runs、連続）。
- `cargo test --locked -p sstp-usernet --lib u2_`: 5/5 PASS（既存4 + 新規1、1回）。
- full lib: **256/0/2**（1回、11.76s）— unit16 の 255/0/2 から +1（新規 fixture）。
- workspace lib: sstp-usernet **256/0/2** + wstp-experimental **36/0/0** = 292/0/2（1回）。
- gateway_relay: **9/9**（1回、2.21s）— 既存の通常系（TCP/UDP half-close/許可/拒否/ICMP local 等）を1回。
- router_integration: **1/1**（1回、0.72s）— 実TLS/SSTP/PPP 2セッションの内部IPv4（ICMP Echo/Reply、UDP、TCP、送信元詐称ドロップ、TTL/チェックサム）を、serve.rs の新しい route_ipv4 入口経由で実行。
- clippy --lib --no-deps -D warnings: exit 0。rustfmt --check src/router.rs src/serve.rs: clean。cargo build --locked: exit 0。
- 実行回数の正確な記録: 新規1 fixture 3 runs（3回連続）/ `u2_` 5件 1回 / full lib 1回 / workspace lib 1回 / gateway_relay 1回 / router_integration 1回。full-suite の三重実行/全target/musl再ビルドは実施せず（musl 未再ビルド・未測定）。
- 容量: ビルド前 /home 68G 空き、/ 77G、/tmp 1%（AGENTS §17 内）。削除なし、増分ビルド。

## 15.4 未達・未測定（完了扱いにしない）

- 実サーバーで `Some(l2_lifecycle_spec)` の I/O は未配線（unit16 の実経路0）。実VXLAN/VTEP/アンダーレイUDP/ARP/MTU/負荷/実NAT/実SSTP/PPPリンク/RSSは未測定。
- `route_ipv4` は今回 `serve::run_session` から実使用になるが、WSTP/TUN 側の未配線 hook（`wstp/src/relay.rs` の `InternalResolver`/`ResolverContext`、`serve.rs` の `build_wstp_config` の `internal_resolver: None`）は未接続のまま。既存 TCP と将来 UDP/TUN を混同しない。実ホストソケットへ内向き仮想IPを迂回させず、新規ポリシー/権限もなし。
- U4 lifecycle の未達メモ（§22.8 にも記載）: `L2Lifecycle::remove_link` は bridge のリンク/セグメントを消すが role 表（`self.roles`）のエントリを削除しないため、除去後 VNI の `role()` は古いロールを返し得る（`boundary` は UnknownVni で拒否）。構築時は role 表と link 表の完全一致を検証するため未定義 VNI は作れないが、remove_link 後に role 表へリンク外 VNI が残る。pruning/事後検査は本単位では追加しない（U4完了扱い・実接続PASSではない）。同種の新規層は追加しない。
- 設計/試験だけで U2/3/4 完了扱いしない。実コネクター（netstack-smoltcp の TCP/UDP/Ping Socket）統合、WSTP UDP/TUN、実VXLAN対向、負荷/メモリ、異常系/fuzz、musl/静的検査は未実施/未測定。既存の standing NOT PASS（Yamux分離、client-initiated clean EOF、no-Yamux 64MiB SHA不一致、fuzz_smoke E0433、Soak INTERRUPTED）とU1残要件は不変。
- U4 はモデル/テストのみで実配線0。実接続PASSではない。

## 15.5 証跡

- `src/router.rs`（`route_ipv4_inner` 抽出/`route_ipv4` 直接委譲/新規 fixture 1件）、`src/serve.rs`（`run_session` の `route_ipv4` 呼び出し）
- `docs/V0_2_0_U2_DATA_PLANE_BOUNDARY.md`（本節）、`docs/V0_2_0_U4_INTERNAL_L2.md`（§22.8 の実行回数訂正と U4 memo）
- `docs/V0_2_0_RELEASE_TRACKER.md`（U2 行の更新）
- 秘密情報・認証情報・生ログ全文は含まない。既存branchへのcommit/pushのみ、PR#1/merge/tag/release/public化なし。

# U2第6単位 (review 8142756035) — Route出口処理の共通関数化と実run_session接続（U2/U3）

review 8142756035 の指示（unit17 4f34019 の独立確認、U2/U3 unit18: `serve.rs` run_session の Route 出口処理を既存の sid/仮想IP/gate/ACL/NAT/VXLAN 参照を使う小さな共通関数にまとめ、実 run_session が呼ぶことまで実装。入口 gate/宛先判定/出口ごとの許可・外部アクセス/既定値/非NATフォールバック/ICMP専用処理/通常終了の制御フローは不変。External ICMP の `continue` と gate 未 ready の `break` の対応を保全し、差分で旧受入条件と等価であることを示す。独立した認可体系や大きな新抽象層は作らない。既存の管理下ローカル通常回帰の router_integration と gateway_relay の正常な選択fixtureのみ各1回。実経路の宛先/バイト一致、通常終了と解放、仮想GWと外部NATの区別を個別証拠。コードに必要な場合のみ最小追加。三重再実行/workspace全試験/L2無関係試験/musl再ビルドは不要。fmt/clippy は変更範囲。次 U3 は InternalResolver/ResolverContext の正常 TCP 入口を既存セッション/API に接続する段階的作業（今回は未接続箇所と既存 API を具体的に1箇所示すだけで、計画だけで完了扱いしない）。無料モデル、同じ branch へ commit/push、PR #1/merge/tag/release/public化なし。）に対応。作業 branch のみ、既存 loopback fixture、文書/コード保全のみ。新規 listener/ソケット/権限/認証/既定値/ポリシー/外部接続/TUN/raw/特権、異常系/fuzz/負荷、実VXLAN/実NIC/実NAT/実SSTP リンクは行っていない。

## 16.1 独立確認（unit17 4f34019）

- `git fetch origin 4f34019082a71175cd39323e5013d1bf84f8a7b8` → local HEAD と同一 SHA。
- `src/router.rs`: 既存 `route` の検証本体を private `route_ipv4_inner` に移し、`route` は `split_ipv4`（ACFC `0xFF 0x03` 対応）のみ、`route_ipv4` は core へ直接。PPP/raw 両入口で同一の検証/分類/delivery。`build_frame` 再wrap/再parse は `route_ipv4` から削除。新 fixture `u2_ppp_acfc_and_raw_ipv4_same_contract` が TTL/checksum/両入口の配送同一性/通常解放を確認（テストコード）。
- `src/serve.rs`: 実 SSTP の PROTO_IPV4 で split 済み `payload` を `route_ipv4(sid, payload)` に渡す（旧 `route(sid,&data)` の再parse/再wrap を廃止）。
- 報告値の確認: `router_integration` 1/1、`gateway_relay` 9/9、full lib 256/0/2 は unit17 で確認（本ラウンドの unit18 変更後も、下の指定通常fixtureを再実行して PASS）。U4 の未定義 VNI は review 指摘の「role map 全体に余剰 VNI がないかの検査がない」点も未達メモに記載（§22.8 の remove_link 後の role 残存と合わせて、構築時検証のみで事後検査なし）。

## 16.2 実装（unit18: 出口処理の共通関数化）

- `src/serve.rs` に private `enum RouteExit { Continue, Proceed }` と `async fn dispatch_route_exit(route, sid, ip, gate, acl, nat, vxlan, icmp_timeout)` を追加。旧 `run_session` の `match router.route_ipv4(sid, payload)` の各アーム（Internal/Dropped、GatewayLocal、Vxlan、External の TCP/UDP と ICMP 専用）をそのまま移動し、External ICMP の `continue` は `RouteExit::Continue` を返して呼び出し側で `continue`、それ以外は `Proceed`。入口の `if !gate.network_ready() { break Ok(()) }` は `run_session` に残す。
- 引数は既存の認証済みセッション文脈の参照（sid、仮想IP、gate、ACL、NAT、VXLAN、ICMP timeout）。新しい受付口/ソケット/ポリシー/既定値/認可体系は作らない。8 引数の clippy 警告は既存セッション文脈を構造体化しないための `#[allow(clippy::too_many_arguments)]`（`run_session` と同じ扱い）。
- 差分の等価性: 旧アームの条件・副作用・ログ・フォールバックは同一。`continue` のみ戻り値に写像し、呼び出し側で同じ `continue`。gate 未 ready の break は呼び出し前に不変。External ICMP は ICMP なら Continue（TCP/UDP NAT に落ちない）、非 ICMP は従来どおり NAT inject。VXLAN は ACL+readiness、NAT フォールバックなし。GatewayLocal は readiness 時のみ NAT inject。Internal/Dropped は no-op。
- 変更なし: 入口 gate、宛先判定（route_ipv4/コア）、出口ごとの許可・外部アクセス、既定値、非 NAT フォールバック、ICMP 専用処理、通常終了の制御フロー（teardown 順）。

## 16.3 fixtureと実測（実コマンド、env.sh、toolchain 1.100.1、host debug、最終コミット状態）

| 試験 | 実測 |
| --- | --- |
| `cargo test --locked -p sstp-usernet --test router_integration` | 1/1 PASS（2.63s、実 TLS/SSTP/PPP 2 セッションの内部 IPv4: ICMP Echo/Reply、UDP、TCP、送信元詐称ドロップ、TTL/チェックサム） |
| `cargo test ... --test gateway_relay -- --exact gateway_tcp_relay_bidirectional_and_half_close` | 1/1 PASS（0.28s、仮想 GW の TCP 双方向/half-close） |
| 同 `gateway_udp_relay_send_receive` | 1/1 PASS（0.19s、仮想 GW の UDP） |
| 同 `gateway_icmp_echo_still_local` | 1/1 PASS（0.19s、ローカル ICMP） |
| `cargo clippy --locked -p sstp-usernet --lib --no-deps -- -D warnings` | exit 0（警告なし。8 引数は allow 済み） |
| `rustfmt --edition 2021 --check src/serve.rs` | clean |
| `cargo build --locked` | exit 0（debug） |
- 実行回数: 指定の通常fixtureのみ各1回（router_integration 1、gateway_relay 3 名×1）。full lib/workspace 全試験、三重再実行、L2 無関係試験、musl 再ビルドは実施せず（musl 未再ビルド・未測定）。
- 容量: ビルド前 /home 68G 空き、/ 77G、/tmp 1%（AGENTS §17 内）。削除なし、増分ビルド。

## 16.4 未達・未測定（完了扱いにしない）

- 外部 ICMP（External arm の Ping Socket 経由）の実経路エンドツーエンドは、指定の通常fixtureには含まれない。`RouteExit::Continue` への写像は差分で示すが、外部 Ping Socket の実 Echo Reply 中継は別単位（U4/既存の未達）であり、本単位で PASS に含めない。
- WSTP/TUN（InternalResolver/ResolverContext、internal_resolver None）、SOCKS5 内部転送、U4 実 VTEP/ARP/MTU/負荷/実 NAT/実 SSTP/PPP リンク/RSS は未実装/未測定。実ホストソケットへの内向き仮想 IP 迂回、新規ポリシー/権限/既定アクセス拡大なし。
- U4 lifecycle の未達メモ（§22.8）: remove_link 後の role 残存/事後検査なし（review 指摘の role map 全体に余剰 VNI がないかの検査なしを含む）。U4 完了扱い・実接続 PASS ではない。
- 設計/試験だけで U2/3/4 完了扱いしない。既存の standing NOT PASS（Yamux 分離、client-initiated clean EOF、no-Yamux 64MiB SHA 不一致、fuzz_smoke E0433、Soak INTERRUPTED）と U1 残要件は不変。
- 依存込み clippy の依存側既存失敗（wstp-experimental type_complexity）は対象外（--no-deps クリーン）。all-targets clippy は既存 fuzz_smoke E0433 のため未使用。

## 16.5 証跡

- `src/serve.rs`（`RouteExit`/`dispatch_route_exit` と `run_session` の呼び出し）
- `docs/V0_2_0_U2_DATA_PLANE_BOUNDARY.md`（本節）、`docs/V0_2_0_U4_INTERNAL_L2.md`（§22.8 の未達メモに role map 事後検査なしを追記）
- `docs/V0_2_0_RELEASE_TRACKER.md`（U2 行の更新）
- 秘密情報・認証情報・生ログ全文は含まない。既存 branch への commit/push のみ、PR #1/merge/tag/release/public化なし。
