# U4-R0〜R2 内部L2SW設計監査（コネクタ非依存コア契約・仕分け）

- レビュー指示: dot-review 8242245307（`report=8242217898` / `STATUS: CONTINUE`）
- 対象pin: 仕様 `863fa6c47ec9c3f6618a6a87b221797602074fd7`（docs/V0_2_0_L2SW_REDESIGN.md, blob `2f1363e1992c4dc893dfdee46a0e5c1c9782c838`）、親仕様 `fc1a24df6dc665d320abf2af7e6f74bf4d68c86e`（blob）、ロードマップ `4b9bbbe1dced751169a56352d0d85e41484ff62f`（blob）、仕様branch tracker `55a30a5e59751be441d41e1fb26c113921ffee5a`（blob）
- 作業: R0（現行調査）/R1（基本設計・移植候補・比較）/R2（再利用・改修・置換・廃止の仕分け）。実装（R3）は開始しない。
- コード変更: なし（このコミットは文書とトラッカー更新のみ）。ビルド/試験は基準確認用。
- 無料モデルのみ。新規dependency/ソケット/待ち受け/認証/issuer/ACL/既定値/ホスト設定/特権なし。サーバーTUN/TAP・実配線・実対向VTEP・実OCIは未実施（NOT RUN）。

## 0. 状態と非目標

- 本文書はR0〜R2の**設計成果**であり、R3の実装でも新L2SWの合格でもない。L2-00〜11の実受入はR4以降、実経路/OCIはさらに後。
- 既存のSSTP/WSTP/SOCKS5/L3/IPAM/NAT/認証/資源制限/非特権方針は変更しない。`src/l2.rs` の静的MAC前提モデルは**新設計の合格証拠にしない**（履歴として保全）。
- 対象作業ツリーは clean、HEAD `4b1c809403dea24d544d4d153e02412678e790a7` = `origin/fix/r41-abnormal-close-reconnect`。作業者競合なし。安全な境界（未commitなし）から1つの作業として文書のみ変更。
- 基準確認（実コマンド）: `cargo test --locked --lib` → 327 passed / 0 failed / 2 ignored（20.91 s）。この基準は本ラウンドのコード変更なしで維持。

---

## 1. R0 現行調査

### 1.1 現行L2経路（実配線あり/なしの区別）

- `[l2_lifecycle]`（実験的・内部TOML、既定無効）を設定した場合のみ、`src/serve.rs:718`（および `src/main.rs:366`）で `L2Runtime::new(owner)` が構築される。`check-config`/`init` はこれを構築しない（`l2_lifecycle_spec` はserve/run時のみ）。
- 実配線（訂正）: `[l2_lifecycle]`（実験的・内部TOML、既定無効）指定時のみ、`serve.rs` が `cfg.l2_lifecycle_spec` から owner を作り（`main.rs` の `check_config` も memory-only で build+close、ソケット/待ち受けは立てない）、`L2Runtime`（ドライバ/ハンドル）を構築する。`L2Runtime` は `VniLinkBridge`（VNI→segment→明示ポート）→ `EthernetSwitch::with_port_delivery_and_broadcast()` → ポート別egressチャネルというin-memory adapter／driver／handles までを構成する。実UDP/VTEP/NIC/L3/NATへの接続は未実装/未測定。`[network.vxlan]` はL3アンダーレイで本境界とは別。
- モデル単体（`l2.rs`の38 fixture、`l2_runtime`/`l2_lifecycle`の計12 fixture）はメモリ内・固定フレーム・通常系中心。実NIC/実VTEP/実UDPアンダーレイ/TUN/ルーター/NAT/実SSTP/PPPには未配線。`src/router.rs`・`usernet.rs`・`socks5_internal.rs`・`tcp_bridge.rs`・`wstp/`はL2モデルを参照しない（L2はL3境界に流さない設計のまま）。
- 注意（訂正）: 過去メモの「`l2`は製品経路0でDCE」は現状では不正確。`[l2_lifecycle]` 有効時は `l2_runtime → vxlan_link → l2` が実際にリンク・実行される（型/定数だけでなくモデル本体）。ただしこのTOMLは実験的・内部で、製品既定は無効。既定ビルドでは未参照。

### 1.2 型/API/定数の実在（R0棚卸し）

| 所在 | 型/関数/API | 主な意味・制約 |
|---|---|---|
| `src/l2.rs` (5525行, test 38) | `Mac`=[u8;6], `FRAME_CAP`=16384, `PORT_CAP`=64（pub(crate), 製品側のリンク上限にも再利用）, `SEGMENT_CAP`=16, `INBOX_CAP`=64, `FDB_CAP`=PORT_CAP, `FDB_OBSERVE_WINDOW_SECS`=60 | モデル/会計の有限値。`FDB_CAP` がポート数と1:1で、MAC収容をポート数に縛る |
| | `PortEntry{macs, inboxes}`, `FdbEntry{port,last_seen,hits}`, `FdbTable{entries}` | `PortEntry` は静的所有権（端末MACリスト）とinbox。FDBは観測表で、既定では配送に不使用 |
| | `EthernetSwitch::{new,with_broadcast,with_dynamic_delivery,with_port_delivery(,_and_broadcast),register,add_terminal,unregister,is_registered,terminal_count,terminals,is_terminal,advance_time,fdb_entry,fdb_entries,forward,recv,recv_terminal,ingress_port,recv_port,peek_port,peek_last_port,port_queued_frames/bytes,queued_frames/bytes}` | 明示選択の複数モード。`register` は1ポート1MAC（`add_terminal` で追加可）。`forward` は静的所有権が主体、`with_dynamic_delivery` はFDB一致時のみFDB優先・不一致は静的、port配送はFDB不一致で `DroppedUnlearned`（静的フォールバック無し） |
| | `L2Network::{new,add_segment,add_segment_with,add_broadcast_segment,remove_segment,segment,segment_count,queued_frames/bytes,fdb_entries_total,resource_snapshot,queued_payload_upper_bound,...}` | セグメント独立（VNIスコープではない）。`add_segment_with` は任意スイッチ挿入（テスト/生成用） |
| | `ForwardOutcome`/`PortForwardOutcome` | 配送/未知/折返し/グループ/キュー満/ペイロード/サイズ/未学習の別結果。**未知ユニキャストのフラッディング結果は存在しない**（`DroppedUnknown`） |
| `src/vxlan_link.rs` (609行) | `VniLinkSpec{vni,segment,link_ports}`, `LinkBoundary`, `PortRole{Ethernet,Vxlans}`, `LinkIn{outcome,inner,egress_ports}`, `VniLinkBridge::{new,link_spec,link_count,link_specs,register_port,add_terminal,detach_port,receive,send,peek_port,...}`, `BridgeError`（EmptySpec/DuplicateVni/DuplicateSegment/InvalidLinkPorts/TooManyPorts/DuplicatePort/UnknownVni/SegmentMissing/PortNotRegistered/NotALinkPort/RoleCoverage/RoleMismatch/Decap/Invariant/InnerTooShort/L2） | VNI→segment→ポートの明示対応。ポートIDはブリッジ全体で一意。1 VNI=1 segment。`with_port_delivery_and_broadcast()` 固定 |
| `src/l2_lifecycle.rs` | `L2LifecycleSpec{links,roles,terminals}`, `L2LifecycleError{Empty,RoleCoverage,SurplusVni,UnknownTerminalPort,Bridge}`, `owner_for_run`, release | `terminals` は**管理者指定の初期静的MAC**（`L2PortCfg.macs`）。空なら未登録/非配送。動的学習は含まない |
| `src/l2_runtime.rs` | `L2Runtime::{new,register_port,unregister_port?,detach_port,take_port,role,try_recv,try_send?/EthPortHandle::try_send,try_recv,close,abort,stats}`, `EthPortHandle`/`VxlansPortHandle`/`L2PortHandle`, `RuntimeStats{frames_in,frames_out,egress_dropped,detaches,fdb_expired,egress_frames_reclaimed,...}`, `L2RuntimeClose{joined,release}` | ドライバタスク＋チャネル。`INGRESS_CAP`/`EGRESS_CAP`=64/ポート、`PENDING_CAP`=256（egress共有）。キュー上限は**フレーム数**で、バイト上限はモデル側（`FRAME_CAP`/共有ペイロード） |
| `src/config.rs` | `L2LinkCfg{vni,segment,ports[]}`, `L2PortCfg{port,role,macs[]}`, `L2PortRole{Ethernet,Vxlans}`, `resolve_l2_lifecycle` | vni 1..=0xFFFFFF, segment≠0, port≠0, ポート重複/未知terminal/VNI過剰/ロール網羅を起動時エラー（fail closed）。`deny_unknown_fields` |
| `src/serve.rs` / `src/main.rs` | `l2_port(vni,port)` ハンドル公開、`L2Runtime::new` | 実験的内部セクションの配線のみ。`[network.vxlan]`（L3）とは別 |

### 1.3 旧制約（今回の設計が引き継がないもの）

1. **ポート生成にMAC/端末登録が必須**（`register`/`add_terminal` はMACが引数、`terminals` 空は未登録）。新規ポートをMAC無しで作るAPIが無い。
2. **静的所有権が配送の主**。FDBは観測専用（既定）またはFDB一致時の補助（port配送）。MAC移動で配送先が変わる挙動は、既定ではFDB不使用のため起きない。
3. **未知ユニキャストのフラッディングなし**（`DroppedUnknown`）。BCは明示選択＋登録済みポートのみ、MCは `DroppedGroup`。
4. **FDB/ポート/セグメントの独立が弱い**: `FDB_CAP == PORT_CAP`、`register` は1ポート1MAC（追加端末は可だがFDB上限はポート数）。「1ポートに多数MAC、ポート数に制約されない学習」を表現できない。
5. **VNIスコープが無い**: FDBはセグメント単位（`L2Network`のsegment）で、VNIはブリッジ設定の対応付けのみ。VNI別の学習/期限/独立のAPIなし。
6. **ポート単位キューはあるが端末inboxと予算共有**、フレーム数上限中心。MAC数/ポート別MAC上限/全体バイトの独立契約なし。低速ポートの分離はチャネル/共有pendingで一部あるが、コア契約の単位ではない。
7. **ポートセキュリティ/静的保護/ingress送信元MAC制限/静的FDBピン留め**のAPIなし（登録MACは静的だが、学習や移動を制御する意味の保護ではない）。
8. **時間**: `advance_time` はモデル仮想秒（60s観測）。製品は実時間で、コアの契約（注入可能な時計/決定的試験）に抽出されていない。
9. **同期/回収**: ドライバ1タスク＋チャネルで回収するが、コアAPIは `&mut self` の同期モデル。コア単体で時計/キュー/離脱/世代を検証する契約になっていない（世代/generationの概念が無い）。

### 1.4 L2-00〜11 との対応（現状判定）

| ID | 必須 | 現行（モデル/配線） | 判定 |
|---|---|---|---|
| L2-00 | コネクタ非依存コア契約・監査 | `l2`は`vxlan::ETH_LEN`/定数と製品境界に結合、`vxlan_link`がコーデックと結合。コア単体・時計/世代・独立資源のAPIなし | 不一致（再設計要） |
| L2-01 | 未登録MACの動的ポート作成と学習 | ポート作成はMAC/端末必須、動的学習は観測のみ | 不一致 |
| L2-02 | FDBによる既知ユニキャスト | 静的所有権が主、FDBは一致時のみ | 部分（新ゲートでは不十分） |
| L2-03 | 未知ユニキャスト（各egress1、別VNI非配送） | フラッディングなし | 不一致 |
| L2-04 | BC/MC（セグメント内egress1、折返し/混入なし） | BCは明示選択・登録ポートのみ、MCなし | 不一致 |
| L2-05 | MAC移動後の新ポート配送/旧ポート非配送 | 既定はFDB不使用、移動で配送先が変わらない | 不一致 |
| L2-06 | エージング/離脱/再利用/セグメント削除後の解放 | モデルに期限・離脱・セグメント削除・解放あり（観測/静的併用） | 部分（コア契約として再定義） |
| L2-07 | VNI/セグメント独立（同じMAC共存、学習/データ/寿命独立） | セグメント独立あり、VNIスコープ/学習のVNI分離なし | 部分（要VNI対応） |
| L2-08 | 独立有限資源（ポートより多MAC、ポート別MAC上限、満杯/回収） | `FDB_CAP=PORT_CAP`、ポート1MAC前提、独立MAC上限なし | 不一致 |
| L2-09 | ポート単位の有限キュー（数/バイト、低速分離、満杯/離脱会計） | ポートFIFO＋inbox、共有ペイロード、フレーム数中心 | 部分（再定義） |
| L2-10 | 任意ポートセキュリティ（通常学習と固定/MAC上限の区別、認可保持） | 登録MACのみ、MAC上限/送信元制限/静的保護APIなし | 不一致 |
| L2-11 | 実VXLAN/各コネクタ/非特権OCI | mock/loopback/モデル。実VTEP/実NIC/実OCI NOT RUN | NOT RUN |

- 旧fixtureの合格数（例: l2 38、`l2_runtime`/`l2_lifecycle` 12、`vxlan_link` 系）は**新ゲートの合格数に読み替えない**。旧制約を固定する試験は変更/置換/廃止する（R2）。

---

## 2. R1 基本設計（コネクタ非依存L2SWコア）

### 2.1 設計原則（仕様の必須要件をコア契約へ落とす）

1. **依存方向は adapter → core のみ**。coreはVXLANカプセル/UDPソケット/VTEP/PPP/TUN/SOCKS5/L3/ルーター/IPAM/NAT/認証/アンダーレイACL/アダプタ固有型を参照しない。Ethernetの共通型（Mac/EtherType/フレーム長）は中立部品（core内 or 独立の中立モジュール）に置く。
2. **ポートとMACの独立**: `PortId`+`PortGeneration`、`SegmentId`（中立。VNIはadapterが1:1対応付け）、`Mac`。ポート作成はMAC不要。MACはFDB/学習で扱う。静的MACは任意のエントリ/ポートセキュリティであり、動的学習の前提にしない。
3. **資源と判断の単一所有**: coreがFDB/学習/移動/aging/転送先/フラッド/ポートキュー/資源会計/離脱回収を所有。adapterはI/O・カプセル化・認可・スケジューリング・L3/ARP境界のみ。
4. **フレームはEthernet単位**（IP解釈なし）。L3コネクタへEthernetフレーム/BCを直接流さない。L3はadapter側の境界で扱う。
5. **決定的試験**: 時計は注入可能（`Clock` trait: 実時間/仮想）。配送は同一入力・同一時計で決定的。非同期I/Oなし（ownerタスク or `&mut self`）。
6. **有限・観測可能**: ポート数/FDB数/ポート別MAC数/ポート別フレーム数/バイト数/全体メモリの独立上限と満杯ポリシー。ドロップは理由付きで観測（戻り値/統計）。ロックを低速ポートの書き込み待ち中に保持しない（owner単一タスク or チャネル）。

### 2.2 提案するコア型/API（設計案・R3で確定）

```text
core (l2_core):
  Mac = [u8;6], EthType(u16), Frame { bytes: [u8; FRAME_CAP], len: u16 }  // 中立・固定/可変はR3で確定
  PortId(u32), PortGeneration(u32), SegmentId(u32)   // VNIはadapter側で SegmentId へ1:1
  FdbKind = Dynamic | Static | Protected(static pin)
  FdbEntry { port: PortId, port_gen: PortGeneration, kind: FdbKind,
             last_seen: Instant/Time, hits: u64, static_pin: Option<StaticPin> }
  PortConfig { segment: SegmentId, max_macs: Option<u32>,
               allowed_egress: Option<BTreeSet<PortId>>,   // フラッド/BC対象の明示制限
               ingress_source_mac: Option<MacMask>,          // 任意（通常学習と独立）
               protected: bool }                              // 静的保護/上限
  Policy { max_ports, max_fdb, max_frames_per_port, max_bytes_per_port,
           max_frames_global, max_bytes_global, aging: TimeDelta,
           flood: FloodScope { same_segment_only, allowed_egress },
           overflow: OverflowPolicy { drop_newest | drop_oldest, observable },
           learn: LearnPolicy { dynamic, protected_static, port_limits } }
  Clock trait { now() -> Time }  // RealClock / VirtualClock
  Core::new(policy, clock) -> Result<Self, CoreError>
  Core::add_port(port, cfg) -> Result<PortId, CoreError>          // MAC不要
  Core::remove_port(port) -> Result<(), CoreError>                // 世代更新/キュー/FDB解放
  Core::remove_segment(segment) -> Result<(), CoreError>
  Core::add_static(entry) / add_protected(entry)                   // 任意・静的
  Core::ingress(Ingress { port, frame }) -> IngressResult          // 学習/移動/転送/フラッド/ドロップ理由
  Core::poll_egress(port) -> Option<Egress { port, frame, kind }>  // 1フレーム/ポートFIFO
  Core::snapshot() -> Snapshot { ports, fdb, queues, resources }
  Core::stats() -> Stats { learned/moved/expired/dropped{reason}/reclaimed }
```

- 転送（ingress）: フレーム長/ヘッダ検証 → 送信元学習（可/制限に従う）→ 宛先解決（静的/保護/動的、世代一致）→ 宛先=ingressなら折返し（BC/MCはingress除外）→ 既知は該当egressポートへ1コピー、未知はセグメント内egressへポート毎1コピー、BC/MCは許可egressへ。キュー満/全体上限/ポート離脱/サイズは理由付きドロップ。
- MAC移動: 動的エントリの観測ポート変更を許す（静的/保護/送信元制限/ポートMAC上限が優先）。移動はFDBのみ更新し、配送は次パケットから。古いキューはポート離脱時のみ破棄（移動では破棄しない）。エージングは単調時計・期限後は未知規則へ。
- 世代: ポートID再利用時に`PortGeneration`を更新し、FDB/キュー/進行中egressの旧世代を無効化。adapterはegress送信時に世代を確認（必要ならR3でハンドルに埋める）。
- ポートセキュリティは通常学習と別契約: 静的FDBピン（動的上書き/agingなし）と、任意のingress送信元MAC制限/ポート別MAC上限を独立に設定・試験。認可（VTEP/接続元/所属/ACL）はadapter側で、コアは知らないMACを許可済みポートで学習するだけ。

### 2.3 OpenBSD実績コードの調査と移植対応表（R1の第一候補）

確認したpin（GitHub `openbsd/src` masterから取得し `git hash-object` で一致確認）:

| ファイル | blob | 実測サイズ/ハッシュ | 許諾 |
|---|---|---|---|
| `sys/net/if_etherbridge.c` | `8159e1acd50a476b1bd0c51a53d52b709eb78fa6` | 16766 B / `8159e1acd50a476b1bd0c51a53d52b709eb78fa6` | ISC 2条項（Copyright (c) 2018, 2021 David Gwynne） |
| `sys/net/if_etherbridge.h` | `6002e72bcce654cdb5584b05a96467d285a09980` | 4081 B / 同ハッシュ | 同上 |
| `sys/net/if_veb.c` | `18124359ad8f1c69e42560c77c05dc89f0a062a0` | 80686 B / 同ハッシュ | ISC 2条項（Copyright (c) 2021 David Gwynne） |

- `if_etherbridge.{c,h}`: ポート操作を**コールバック**（`eb_op_port_eq/take/rele/ifname/sa`）で抽象化し、FDBは `eb_entry`（`ebe_addr` 48bit相当を64bit、`ebe_port` 不透明ポインタ、`ebe_vs` 副VID 16bit、`ebe_type` DYNAMIC/STATIC/DEAD、`ebe_created/age`、SMR/RBT/キューの複合エントリ）で保持。`etherbridge_map/map_ea` で学習/静的登録、`resolve(_entry/_ea)` で解決、`filter` でフィルタ、`detach_port`/`flush` で回収、`set_max/get_max`（`eb_max`）、`set_tmo/get_tmo`（`eb_max_age`）、`etherbridge_age` で期限。vidテーブル（`eb_table`）＋RBT。
  - 移植対応（元→Rust core）: `etherbridge_init/up/down/destroy`→`Core::new/remove_*`（ドライバ/ライフサイクルはadapter/runtime側）/`etherbridge_map(_ea)`→`add_static`+`learn`（ingress内）/`resolve(_entry/_ea)`→`lookup`（転送前）/`etherbridge_filter`→`PortConfig.allowed_egress`/`ingress_source_mac`/ポリシー/`etherbridge_detach_port`→`remove_port`（世代/キュー/FDB回収）/`etherbridge_flush`→`remove_segment`/キュー破棄/`set_max/get_max`→`Policy.max_fdb`等/`set_tmo/get_tmo`→`Policy.aging`+`Clock`/`etherbridge_age`→`expire`（単調時計）。
  - 持ち込まない: `struct pool`、SMR/`smr_entry`、RBTのC実装（`BTreeMap`で代替）、`mutex`/`timeout`/`ifqueue`、カーネルの`mbuf`/`ifnet`、`sockaddr_storage`、ifname/saのI/O。ポートは`PortId`＋世代で表現し、コールバックはadapterのハンドル解決に置換。
- `if_veb.c`: ポート追加/削除/`veb_port_set_protected`/`set_pvid`、VIDマップ（12bit vid→ビットマップ）、PVLAN、ルールリスト（フィルタ）、`veb_port_input`/`veb_pf`/`veb_pvlan_filter`/`veb_broadcast`/`veb_transmit`/`veb_span`、`veb_enqueue`（`if_enqueue`）、`veb_p_take/rele`。
  - 移植対応: `veb_add_port/del_port`→`add_port/remove_port`、`set_protected/set_pvid`→`PortConfig.protected`/VID→セグメント対応（adapter）/`veb_rule_*`→`Policy`＋`PortConfig`（フィルタはadapter/L3境界へ分離可能な範囲でcoreのポリシーに）/`veb_broadcast`/`veb_transmit`/`veb_span`→コアのフラッド/転送/`veb_if_enqueue`→`poll_egress`/キュー/`veb_p_take/rele`→ポートハンドル所有権。
  - 注意: if_vebのVID/PVLANは12bit/VLAN前提。**その上位ビットを24bit VNIにそのまま流用しない**（コアは`SegmentId`、adapterがVNI 24bitへ一意対応）。L2-07/10/統合計画でVNI 1/65537、同MAC別ポート、静的ピンと送信元制限の独立を**予防**として試験（現実装の切捨て確認ではない）。
  - `veb_pf`（フィルタ/ルール）や`veb_span`（スパンポート）は本製品の必須基本機能ではない。必要ならadapter/ポリシー側に限定し、coreの必須契約に混ぜない。

### 2.4 実装方式の比較（R1監査）

| 候補 | 機能適合 | 非特権OCI/サーバーTUN不要 | ポート境界/API | ライセンス/配布/静的musl/依存 | 障害/保守/コスト | 判定 |
|---|---|---|---|---|---|---|
| (A) VDE等を独立部品として利用 | 学習/FDB/aging/複数ポートは実績あり | 要確認（VDEはユーザー空間だが依存/実行環境が大きい） | VDE固有API/ソケット | **GPL系と理解（要確認）**。MIT OR Apache-2.0の製品へリンクは別判断 | 既存資産/依存増/ビルド複雑 | ライセンス判断なしには不採用 |
| (B) 既存スイッチ実装のライブラリ利用・適合部分再利用 | 候補次第 | 要確認 | ライブラリAPI次第 | ファイル/ライブラリ単位で確認必要 | 依存/バージョン固定 | 許諾依存の成熟ライブラリが見つかれば候補。現時点で未特定 |
| (C) OpenBSD実績コアのRust移植（独立） | 学習/FDB/移動/aging/ポート/キュー/回収に適合（要R3試験） | ユーザー空間・非特権で設計可能（TUN/カーネル不要） | 明示的なcore API/port+segment | ISC 2条項（3ファイル確認済）/MIT OR Apache-2.0と両立/新規依存なし | 移植検証/試験コスト。カーネル依存は置換 | **コア第一候補** |
| Linux Bridge | 設計参照（学習/転送/aging） | カーネル機能（直接利用は不可・設計参照のみ） | なし（カーネル） | GPL-2.0（カーネル） | 直接利用不可 | 参照のみ |

- 選定理由: コアの必須要件（ポート/MAC/FDB/キュー/世代/時計/資源の独立）を満たすには、ポート操作をコールバック化したOpenBSDの`etherbridge`と、ポート/フラッド/転送の`if_veb`が最も直接的な実績。ISCで許諾確認済み。GPL候補は製品ライセンス方針の別判断が必要なため、R1では採用しない。Linux Bridgeはカーネル依存で利用対象外（設計参照）。
- ライセンス: 3ファイルはISC 2条項の許諾文と著作権表示を確認。移植時は著作権/許諾表示を保持し、出典pin（上記blob/版）と対応表を配布物に残す。GPLコードをRustへ書いてもGPL条件が消えるとは扱わない。`sstp-usernet`のMIT OR Apache-2.0方針との適合はファイル単位で確認（本監査では3ファイルのISCのみ確定、VDE/他は要確認）。法的適合の確定ではない。
- 新dependency: 現時点で追加しない（R3でも追加する場合は根拠/ライセンス/静的muslを先に記録し承認を得る）。

### 2.5 コア契約と試験階層（L2-00〜10の対応）

- 段階: (1) core単体の決定的fixture（Ethernetフレーム＋複数ポートのみ。ソケット/VXLAN/L3/コネクタなし）→ (2) adapterのframe/port契約＋codec/境界 → (3) core+adapter統合 → (4) 実VXLAN/他コネクタ/非特権OCI（L2-11）。
- L2-00: coreが`vxlan`/UDP/L3/コネクタ型を参照しないこと（依存検査＋コンパイル/単体試験）。
- L2-01: MAC未登録で`add_port`→複数ポート・多数MACを静的登録なしで学習。
- L2-02: 既知ユニキャストは該当egress 1、折返しなし。
- L2-03: 未知ユニキャストは同一セグメントの許可egressへ各1、別VNI（別segment）へ非配送。
- L2-04: BC/MCはセグメント内許可egressへ各1、ingress折返し/別VNI混入なし。
- L2-05: 許可動的ポート間のMAC移動後、新egressのみ/旧egressへ送らない。
- L2-06: aging/ポート離脱/再利用/セグメント削除後のFDB/キュー解放と世代無効。
- L2-07: 同一MACの別セグメント共存、学習/データ/寿命の独立、VNI 1/65537の分離。
- L2-08: ポート数より多いMAC、1ポートの多数MAC、各上限の独立した満杯挙動/回収（`FDB_CAP`をポート数から分離）。
- L2-09: ポート別フレーム/バイト上限、低速ポートの影響分離、満杯/離脱の会計。
- L2-10: 通常動的学習と、静的固定/ポートMAC上限/ingress送信元制限の区別、認可/静的保護/分離の維持（静的ピンと送信元制限の独立）。
- 予防（試験に含める）: VNI 1/65537、同MAC別ポート、静的FDBピンと任意送信元制限の独立、port generation再利用。

### 2.6 構成値/満杯時ポリシー（案・既存製品TOMLの既定は変更しない）

- ポート数、FDB数、ポート別MAC数、ポート別フレーム/バイト、全体フレーム/バイト/メモリを独立設定（`[l2_lifecycle]`または製品`[network.vxlan]`側。名前/既定はR3で確定）。
- 満杯: 学習は拒否（既存エントリ保護、静的エントリは保護）、転送は理由付きドロップ（`QueueFull`/`PayloadBound`等）。退避（evict）は必要なら明示ポリシーとして限定し、既定は拒否/保留。エージングは単調時計。
- キュー: ポート毎FIFO（フレーム数/バイト）、フラッドはポート毎1フレーム。低速ポートは別チャネル/別上限で他ポートを待たせない（owner単一タスクならキューで吸収、待機中にロック保持しない）。

---

## 3. R2 再利用・改修・置換・廃止の仕分け

| 対象 | 種類 | 処置 | 理由/備考 |
|---|---|---|---|
| `src/l2.rs` `EthernetSwitch`/`PortEntry`/`FdbTable`/`L2Network`/定数 | モデル | **置換**（新`l2_core`へ）。旧API維持のための結合を残さない | 静的MAC/ポート=FDB/世代なし/フラッドなし。履歴はGitに保全 |
| `src/l2.rs` の旧試験38件 | 試験 | 履歴保全＋**新契約へマッピング**。旧制約固定（1ポート1MAC、FDB観測専用、明示BC、フラッドなし、port配送の静的フォールバック廃止前挙動）は変更/置換/廃止 | 合格数を新ゲートに読み替えない |
| `src/vxlan_link.rs` `VniLinkBridge`/`VniLinkSpec`/`LinkIn`/`BridgeError`/`PortRole` | アダプタ/境界 | **改修**: 新core APIへ再配線（VNI→segment 1:1、`with_*`の暗黙選択を廃止し明示、`LinkIn`/`egress_ports`を新outcomeに） | コーデック（`crate::vxlan`）は**再利用**。境界の責務は維持 |
| `src/l2_lifecycle.rs` spec/owner/release | 設定/ライフサイクル | **改修**: `terminals`→静的/保護エントリ（MAC任意、動的学習と分離）/releaseで新coreのキュー/FDB/世代回収 | 製品TOMLではなく実験的内部セクションのまま |
| `src/l2_runtime.rs` driver/handles/stats/close/abort | ランタイム | **改修（再利用可）**: ドライバ/チャネル/`PENDING_CAP`/close-abort/統計は残し、モデル呼び出しを新coreへ。端末inbox/静的所有の前提を削除 | フレーム数上限/共有pendingの会計は新coreのバイト/フレーム契約に接続 |
| `src/serve.rs`/`src/main.rs` 配線 | 配線 | **改修**: `[l2_lifecycle]`有効時のみ新coreへ。`[network.vxlan]`L3経路は不変 | 既定無効・非特権維持 |
| `src/vxlan.rs` カプセル/デカプセル/ARP/VLAN | 共通部品 | **再利用**（変更なし） | コアはEthernetのみ、カプセル化はadapter |
| `src/router.rs`/`usernet.rs`/`socks5_internal.rs`/`tcp_bridge.rs`/`wstp/*` | 独立成果 | **再利用**（L2から参照しない） | L3/SOCKS5/WSTPの独立性を維持 |
| `docs/V0_2_0_U4_INTERNAL_L2.md`（第1〜14単位の履歴） | 文書 | **履歴として保全**＋本書から参照（旧設計の合格ではないと明記） | 監査/履歴の追跡 |
| 新規 `l2_core`（モジュール/クレート） | コード | R3で実装（今回は未実施） | コネクタ非依存・単体fixtureから |
| 新規 adapter契約/統合/実VTEP/OCI試験 | 試験 | R4/R5/R6（今回は未実施・NOT RUN） | 4段階の順序を維持 |

- 4段階受入: (1) L2-00〜10のcore単体（L2-00含む）→ (2) adapter独立契約 → (3) 統合（VXLAN/実VTEP/多MAC/VNI/戻り経路/L3境界）→ (4) 実コネクタ/非特権OCI（L2-11）。旧静的試験の合格数を新ゲートに読み替えない。
- R3の小単位（例）: coreの型/時計/ポート/セグメント/FDBと学習→転送（既知/未知/BC/MC）→移動/aging/離脱/世代→資源/キュー/ポリシー→ポートセキュリティ独立。各単位でcore単体fixture＋clippy/fmt＋基準lib回帰。R3着手は本設計のレビュー後。

### 3.1 記録上の注意

- 本ラウンドはコード変更なしのため、R0〜R2の「実測」は基準ビルド/試験（327/0/2, 20.91 s）とpin/ハッシュ/ライセンス確認のみ。R3以降の実装/負荷/実配線/実OCIは未実施（NOT RUN）。性能・サイズ・RSS/FDの測定は行っていない。
- `docs/V0_2_0_U4_INTERNAL_L2.md` の旧単位記述は履歴。新設計の受入は本文書のL2-00〜11とR3以降の証拠で判定する。

---

## 4. 2026-12-31 改定（R3d: OpenBSD FDB忠実移植、review 8250282744 の継続）

- 2026-12-31 16:25〜16:30の責任者指示（addendum 8247587729 / 8247749429、CONTINUE 8250282744）により、R3の主目的は「独自試作の改良」ではなく、選定済みOpenBSD中核の忠実なRust移植に変更した。`src/l2_core.rs` の既存FDB/学習/転送は置換対象であり、温存・最小差分・旧試験不変は要求しない（AGENTS.md §0.2、L2SW_REDESIGN §2）。
- 移植元を再GETで固定: `if_etherbridge.c` blob `8159e1acd50a476b1bd0c51a53d52b709eb78fa6`（16,766 B、SHA-1一致確認）、`if_etherbridge.h` blob `6002e72bcce654cdb5584b05a96467d285a09980`（4,081 B）、`if_veb.c` blob `18124359ad8f1c69e42560c77c05dc89f0a062a0`（80,686 B）。ISC許諾全文と著作権（David Gwynne, 2018/2021）をNOTICE/モジュールヘッダに保持する。
- R3d本体（今回）の範囲: **独立FDBコアの移植と設計同期**。`etherbridge_map/resolve_entry/add_addr/del_addr/age/detach_port/flush` の処理順・資源会計・状態遷移を `src/fdb.rs` へ移し、port/queue/ACL/connectorの知識を持たせない。vebのport policy（学習ON/OFF、unknown flood、任意source allow-list、LOCKED、link-local MAC予約、if_vebの順序）は次reviewに持ち越す。`l2_core` への配線はR3d後段（本unitでは独立コア＋fixture）。
- 旧制約の撤回: 「旧API/旧試験の不変」「最小差分」「旧静的契約の不変」「R2で旧実装を保持」は現行U4コアに適用しない。旧 `l2.rs` の静的MAC/FDB観測専用モデルは履歴として保全し、新コアの合格証拠にしない。旧試験は新契約へマッピングし、制約固定のものは変更/置換/廃止してよい。
- 環境依存の差（理由と不変条件）: kernel SMR/mbuf/ifnet/pool/timeoutをRustの所有権・中立Ethernet frame/port FIFO/注入時計へ置換。FDBキーは24bit VNI→中立 `SegmentId` を含む64bit。`add_addr` の C の `num+1 >= max`（ENOSPC）は、既に承認済みの有限cap（同一current handle冪等）を優先し、`num+1 > max` でENOSPCとする意図的適応（off-by-oneを持ち込まない）。`resolve` の `diff > max_age`（unknown）と `age` の `diff >= max_age`（回収）の境界は元実装どおり維持し、fixtureで明示。port参照はRust側ではコアが保持する生きたPortIdで、Cの`eb_port_take`/`ebe_rele`の参照カウントに相当（FDB単体はポートの有効性/ACLを知らない）。
- 実測/証跡: 本unitのfixture・clippy/fmt・lib回帰と、関数対応表（C行範囲→Rust関数）は `docs/V0_2_0_FDB_PORT.md` と `docs/results/R42/` に記録。実VXLAN/実VTEP/実NIC/実OCI/負荷/musl再ビルドは未実施（NOT RUN）。