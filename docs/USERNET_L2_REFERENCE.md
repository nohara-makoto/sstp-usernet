# ユーザーモード仮想 Ethernet・VXLAN 参考文献

**2026-12-31 現行方針との区別:** 本書は記載時点の旧設計/調査/提案/証跡であり、現行実装の規範ではない。v0.2.0の正式要求は [共通仕様](V0_2_0_USERNET_INTEGRATION.md)、[独立汎用L2SW・OpenBSD移植](V0_2_0_L2SW_REDESIGN.md)、[ロードマップ](V0_2_0_ROADMAP.md)。下記の汎用L2対象外・静的MAC維持・U4着手/採用再承認・旧API維持等は現行U4には適用しない。固定VTEP・認可/ACL・非特権・独立L3/コネクタ機能・正式リリースの判断は保持。過去の実測と履歴は改変しない。

- 作成日: 2026-12-15
- 状態: 将来構想の参考資料（実装承認ではない）
- 対象: [AGENDA.md §10.1](../AGENDA.md#101-ユーザーモードvxlan)
- レビュー依頼: [REVIEW_USERNET_L2_VXLAN.md](REVIEW_USERNET_L2_VXLAN.md)
- 現行設計の確認基点: 64b7a0dc0e5037c3f86609b34275b4ba1d3d6c32

VDE (Virtual Distributed Ethernet) はボローニャ大学の Renzo Davoli によるユーザーモード仮想ネットワークの先行研究である。VDE2 のスイッチ、VDE4 の接続抽象化、VXLAN/VXVDE の比較、および UML の BESS 互換ポートを、現行の L3 VPN と将来の外部 L2 接続候補の設計レビューに利用する。

本書は書誌情報と固定コミットへの参照を保存する。論文本文、スライド、第三者ソースの複製・vendoring・実行時依存への追加は行わない。公開日と参照日を区別する。先行研究の主張は現行製品の実測結果ではない。

## 1. 論文・標準・講演

| ID | 文献 | 確認目的 |
| --- | --- | --- |
| R1 | Renzo Davoli, “VDE: virtual distributed Ethernet”, IEEE TRIDENTCOM, 2005. [DOI: 10.1109/TRIDNT.2005.38](https://doi.org/10.1109/TRIDNT.2005.38) / [書誌・概要](https://eudl.eu/doi/10.1109/tridnt.2005.38) | 仮想 Ethernet、プロセス間のネットワーク接続、試験環境の原設計。 |
| R2 | Renzo Davoli and Michael Goldweber, “VXVDE: A Switch-Free VXLAN Replacement”, IEEE GLOBECOM Workshops, 2015, pp. 1–6. [DOI: 10.1109/GLOCOMW.2015.7414109](https://doi.org/10.1109/GLOCOMW.2015.7414109) / [DBLP](https://dblp.org/rec/conf/globecom/DavoliG15) / [大学の業績一覧](https://www.unibo.it/sitoweb/renzo.davoli/publications?page=2) | 分散型の転送方式と標準 VXLAN の設計上の違い。 |
| R3 | Renzo Davoli, “VXVDE: almost zero configuration virtual networking”, FOSDEM 2015. [講演情報](https://archive.fosdem.org/2015/schedule/event/vxvde/) | VXVDE の設計意図、マルチキャスト依存と制約。 |
| R4 | Renzo Davoli, “NFV à la VDE way”, FOSDEM 2018. [著者公開スライド PDF](https://www.cs.unibo.it/~renzo/vsd/old2025/nfvvde.pdf) / [開催記録](https://archive.fosdem.org/2018/schedule/track/sdn_and_nfv/) | 接続モジュールの抽象化、VXLAN/VXVDE の性能比較と安全性上の限界。 |
| R5 | M. Mahalingam et al., RFC 7348, “Virtual eXtensible Local Area Network (VXLAN): A Framework for Overlaying Virtualized Layer 2 Networks over Layer 3 Networks”, 2014-08. [RFC Editor](https://www.rfc-editor.org/rfc/rfc7348.html) | 標準 VXLAN の参照仕様（Informational RFC）。フレーム形式、VNI、MTU、セキュリティの考慮事項。 |
| R6 | Linux kernel documentation, “UML HowTo”, [BESS socket transport / VDE vector transport](https://www.kernel.org/doc/html/latest/virt/uml/user_mode_linux_howto_v2.html#bess-socket-transport) / [v6.12 の文書](https://www.kernel.org/doc/html/v6.12/virt/uml/user_mode_linux_howto_v2.html) | 非特権のパケット境界を保つ Unix ソケット接続、Vector I/O。 |
| R7 | [libvdeplug_vxlan(1) — Ubuntu 24.04 manpage](https://manpages.ubuntu.com/manpages/noble/man1/libvdeplug_vxlan.1.html) / [Debian trixie vdeplug4 source package](https://packages.debian.org/source/trixie/vdeplug4) | VXLAN モジュールの公開インターフェース、実装・配布条件。 |

### 読解時の留意事項

- R1/R2 は書誌・概要を確認した段階。論文全文の査読・再現評価は今後のレビュー対象。
- R4 の PDF p.43（VXVDE performance）では VXLAN と VXVDE の棒グラフが近く、非断片化条件でも近い値を示す。グラフの縦軸に単位の明記がなく、当該ページだけでは測定環境・負荷条件を確定できない。数値を Mbps と断定せず、現代の機材や sstp-usernet への性能保証としない。
- R4 の PDF p.44 は VXLAN/VXVDE のアクセス制御上の制約を説明している。標準 VXLAN に認証・暗号化が備わるという意味ではない。
- 仕様判断では R5 を優先する。VXVDE と標準 VXLAN は別の設計であり、外部標準機器との相互運用は VXVDE の類似したパケット形式だけから保証しない。

## 2. ソースコードの固定参照

確認日: 2026-12-15。以下は上流の当日確認時点のコミットであり、依存バージョンを指定するものではない。

### S1: VDE2 — 仮想 L2 スイッチ

- Repository: [virtualsquare/vde-2](https://github.com/virtualsquare/vde-2)
- Revision: [51f387bbe32cedd4e86d8aeee4bb815a37a31577](https://github.com/virtualsquare/vde-2/tree/51f387bbe32cedd4e86d8aeee4bb815a37a31577)
- [vde_switch.c](https://github.com/virtualsquare/vde-2/blob/51f387bbe32cedd4e86d8aeee4bb815a37a31577/src/vde_switch/vde_switch.c): スイッチ本体・イベント処理。
- [hash.c](https://github.com/virtualsquare/vde-2/blob/51f387bbe32cedd4e86d8aeee4bb815a37a31577/src/vde_switch/hash.c): MAC 学習表・寿命管理を読む起点。
- [port.c](https://github.com/virtualsquare/vde-2/blob/51f387bbe32cedd4e86d8aeee4bb815a37a31577/src/vde_switch/port.c): ポート管理と転送判断。
- [packetq.c](https://github.com/virtualsquare/vde-2/blob/51f387bbe32cedd4e86d8aeee4bb815a37a31577/src/vde_switch/packetq.c): 送信待ちキュー、背圧と破棄。
- [datasock.c](https://github.com/virtualsquare/vde-2/blob/51f387bbe32cedd4e86d8aeee4bb815a37a31577/src/vde_switch/datasock.c): プロセス間のパケット入出力。
- ライセンス確認: [COPYING](https://github.com/virtualsquare/vde-2/blob/51f387bbe32cedd4e86d8aeee4bb815a37a31577/COPYING)、[COPYING.libvdeplug](https://github.com/virtualsquare/vde-2/blob/51f387bbe32cedd4e86d8aeee4bb815a37a31577/COPYING.libvdeplug)。

### S2: VDE4 — ポート抽象化・ユーザーモード VXLAN

- Repository: [rd235/vdeplug4](https://github.com/rd235/vdeplug4)
- Revision: [8648f219faf26fac7de4422b42515f069bc13db5](https://github.com/rd235/vdeplug4/tree/8648f219faf26fac7de4422b42515f069bc13db5)
- [README.md](https://github.com/rd235/vdeplug4/blob/8648f219faf26fac7de4422b42515f069bc13db5/README.md): 共通 API、Virtual Network Locator、モジュール方式と依存関係。
- [libvdeplug_vxlan.c](https://github.com/rd235/vdeplug4/blob/8648f219faf26fac7de4422b42515f069bc13db5/libvdeplug4/libvdeplug_vxlan.c) / [manpage](https://github.com/rd235/vdeplug4/blob/8648f219faf26fac7de4422b42515f069bc13db5/man/libvdeplug_vxlan.1): 標準 VXLAN 接続の参照実装。固定 VTEP 候補との差異を確認する。
- [libvdeplug_vxvde.c](https://github.com/rd235/vdeplug4/blob/8648f219faf26fac7de4422b42515f069bc13db5/libvdeplug4/libvdeplug_vxvde.c): 分散型の転送先管理を比較する。
- [libvdeplug_switch.c](https://github.com/rd235/vdeplug4/blob/8648f219faf26fac7de4422b42515f069bc13db5/libvdeplug4/libvdeplug_switch.c): 軽量スイッチとポート境界。
- [libvdeplug_seqpacket.c](https://github.com/rd235/vdeplug4/blob/8648f219faf26fac7de4422b42515f069bc13db5/libvdeplug4/libvdeplug_seqpacket.c): Unix sequential-packet ソケット接続。UML BESS 互換性は別途確認する。
- ライセンス確認: [COPYING](https://github.com/rd235/vdeplug4/blob/8648f219faf26fac7de4422b42515f069bc13db5/COPYING)、[COPYING.libvdeplug4](https://github.com/rd235/vdeplug4/blob/8648f219faf26fac7de4422b42515f069bc13db5/COPYING.libvdeplug4)。VXLAN/seqpacket のソース冒頭には LGPL-2.1-or-later の記載がある。
- VDE4 の通常のプラグイン方式は共有ライブラリを使用し、README に libexecs の依存も記載される。設計の参考と、現行製品へライブラリを直接リンクする判断は分離する。

### S3: BESS — パケット処理基盤と Unix ソケットポート

- Repository: [NetSys/bess](https://github.com/NetSys/bess)
- Revision: [1d8f708fec00e14cf1d840adebd588a8137dcac8](https://github.com/NetSys/bess/tree/1d8f708fec00e14cf1d840adebd588a8137dcac8)
- [README.md](https://github.com/NetSys/bess/blob/1d8f708fec00e14cf1d840adebd588a8137dcac8/README.md) / [Unix socket driver](https://github.com/NetSys/bess/blob/1d8f708fec00e14cf1d840adebd588a8137dcac8/core/drivers/unix_socket.cc) / [driver header](https://github.com/NetSys/bess/blob/1d8f708fec00e14cf1d840adebd588a8137dcac8/core/drivers/unix_socket.h) / [公式ポート解説](https://github.com/NetSys/bess/wiki/Built-In-Modules-and-Ports)
- BESS はモジュールを構成してデータパスを作る基盤であり、それ自体が固定機能の L2 スイッチではない。
- BESS 全体の依存関係と、UML が利用する BESS 互換 Unix ソケット接続の契約は別物として扱う。
- ライセンス確認: [COPYING](https://github.com/NetSys/bess/blob/1d8f708fec00e14cf1d840adebd588a8137dcac8/COPYING)。

### S4: slirp4netns — BESS 互換サーバーの実例

- Repository: [rootless-containers/slirp4netns](https://github.com/rootless-containers/slirp4netns)
- Revision: [1326659768a66f924217a1066d19e158d48007b5](https://github.com/rootless-containers/slirp4netns/tree/1326659768a66f924217a1066d19e158d48007b5)
- [manpage](https://github.com/rootless-containers/slirp4netns/blob/1326659768a66f924217a1066d19e158d48007b5/slirp4netns.1.md) の BESS MODE / [main.c](https://github.com/rootless-containers/slirp4netns/blob/1326659768a66f924217a1066d19e158d48007b5/main.c) / [slirp4netns.c](https://github.com/rootless-containers/slirp4netns/blob/1326659768a66f924217a1066d19e158d48007b5/slirp4netns.c)。
- BESS モードは v1.2.0 以降。公開マニュアルでは 1 BESS サーバーにつき UML 1 インスタンスという制約がある。複数ポートスイッチの実証とは区別する。
- ライセンス確認: [COPYING](https://github.com/rootless-containers/slirp4netns/blob/1326659768a66f924217a1066d19e158d48007b5/COPYING)。

### S5: 現行スタックと境界

- [netstack-smoltcp 0.2.5 API](https://docs.rs/netstack-smoltcp/0.2.5/netstack_smoltcp/) / [upstream](https://github.com/cavivie/netstack-smoltcp) / [smoltcp](https://github.com/smoltcp-rs/smoltcp)。
- 現行の依存は [Cargo.toml](../Cargo.toml)、解決バージョンは [Cargo.lock](../Cargo.lock) を正とする。
- smoltcp 自体の Ethernet 対応と、netstack-smoltcp が提供する現行 IP パケット API は同一ではない。既存の公開 API で必要な境界を扱えるかをレビューする。

## 3. ライセンスと保存方針

本リポジトリの MIT OR Apache-2.0 と、上流各ファイルの GPL/LGPL/BSD 等は別々に評価する。特に LGPL ライブラリの静的リンクは再リンク可能性等の配布義務を検討する必要がある。GitHub のリポジトリ単位のライセンス表示だけで判断しない。ソースの参照、独立した設計、直接流用、リンク、配布を区別する。R4 のスライドには原則 CC BY-SA 4.0 の表示があるが、本書には図や本文を転載しない。

本資料作成時に第三者ソースの完全監査、ビルド、ベンチマーク、相互運用試験、ライセンスの法的判断は行っていない。採否を決定する前に、レビューで参照箇所と根拠を確認する。
