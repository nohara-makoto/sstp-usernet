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
