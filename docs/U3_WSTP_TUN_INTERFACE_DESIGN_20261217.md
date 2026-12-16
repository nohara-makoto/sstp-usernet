# U3 WSTP TUN クライアント インターフェース設計（2026-12-17）

- 状態: 設計/インターフェースのみ。実装/正式採用ではない。U3 の実機 ABC 6方向は NOT RUN/BLOCKED。
- 対象: Charlie（Linux WSTP TUN クライアント）と Alice/Bob（SSTP）間の共通IP許可 TCP/UDP、新規接続の双方向。
- 制約: サーバーTUN/TAPなし、追加特権/raw/packet socket/カーネル機能/ホストrouting・FW・sysctl変更なし。TUNはクライアント側の明示特権/オペレータ管理経路。既存ライブラリ無改変、自作TCP/IP/暗号/unsafeなし（自作クレートは `#![forbid(unsafe_code)]`）、fail closed、疑似成功禁止。
- 正式採用/新プロトコル/任意IP搬送は別レビュー。Linux musl static/Windows native の方針を維持（U3 PoCはLinux TUN、Windows TUNは後続）。

## 1. 目的と範囲

- Charlie の TUN に現れるIPv4パケットを、既存 WSTP Client Core のTCP/UDPフローに変換し、SSTP端末（Alice/Bob）との新規通信を双方向に成立させる。
- 対象: IPv4ユニキャストのTCP/UDP、VPN内部（仮想サブネット内の他端末）と許可された外部（NAT/Ping Socket の範囲）。ICMP Echo は外部のみ非特権Ping Socket、内部は仮想ルーター。IPv6/ブリッジ/ARP/DHCP/VLAN/ブロードキャスト/マルチキャスト/フラグメントは対象外（フラグメントは明示破棄し、必要なICMPエラーはRFCに従う）。
- 既存接続の応答を新規接続の成功に数えない。各セルは独立した新規接続で確認する。

## 2. 構成（概念）

```text
Charlie host
  TUN fd (10.200.0.x/…)
    |  read/write IPv4 packets
  TunPump（分類/検証/MTU/ICMPエラー/回収）
    | 内部: 仮想ルーターへ（他VPN端末）
    | 外部: WSTP Client Core のTCP/UDPフロー（ユーザー空間NAT相当）
  WSTP Client Core（既存L4: TCP終端/UDPデータグラム、受動/能動）
    | 既存WSP/TLS/PPP（サーバー側）
    v
  WSTP Server -> 共通IPAM/仮想ルーター -> Alice/Bob
```

- TUN の所有権は Charlie 側プロセス/オペレータ。サーバーは TUN を開かない。TUN デバイス作成/アドレス/ルートはオペレータまたはクライアント起動時の明示手順（サーバーは権限変更/昇格をしない）。
- TunPump は TUN の read/write を非同期/有限バッファで扱い、IPパケットの境界/長さ/チェックサム/フラグメント/MTU/TTLを検証済みAPIで処理。独自TCP/IPスタックは作らない。
- WSTP Client Core 側でTCPを終端し、OSの通常ソケットで外部へ接続（または内部は既存ルーターへ）。UDPはデータグラム単位、フロー表/アイドル/上限/応答元確認。受動着信（サーバー→Charlie）が必要な場合は、明示的なlisten/acceptブリッジを設け、フローキー（session/user/generation/5-tuple）で既存フローと混同しない。
- 内部宛て（仮想サブネット内の他端末）は外部NATソケットを作らず、共通IPAM/仮想ルーターの転送へ。外部宛てのみユーザーモードNAT/Ping Socketの中継へ。宛先ポリシー（loopback/link-local/メタデータ/未指定/ブロードキャスト/マルチキャスト/仮想サブネット/非グローバル既定拒否、必要CIDR明示許可）をソケット生成/送信前に適用。

## 3. データパスと状態

### 3.1 能動発信（Charlie → 相手）

1. TUN から受信したIPv4パケットを検証（送信元=Charlieの割当IP、宛先、プロトコル、TTL、フラグメント/MTU）。
2. 内部/外部を判定。内部は共通ルーターへ、外部はACL/上限/接続数/タイムアウトを適用。
3. TCP: 既存 Client Core のコネクション確立（または新規フロー）→ OSソケット `connect` → 双方向バイト中継（backpressure、half-close、RST/失敗、EOF、タイムアウト）。UDP: フローキー（session/user/generation/送信元IP/ポート/宛先IP/ポート）でOS UDPソケットを生成し、応答元確認/アイドル/上限。
4. 応答/転送パケットは TUN へ書き戻す前に送信元/宛先/TTL/チェックサム/MTUを調整（NAT相当）。外部から見える送信元はホスト/コンテナのアドレス。

### 3.2 受動着信（相手 → Charlie）

1. 外部/内部からの新規フロー（サーバー側で受け付けたもの）が Charlie のTUN IP宛てなら、Client Core の受動accept/ブリッジへ。
2. フローは Charlie の現在セッション/世代に紐付け。TUN のIP/世代が変わったら旧フローは破棄（`deliver_if_current` 相当）。新規着信はACL/許可/上限の後にのみ。
3. 戻りパケットは TUN へ。既存セッションの応答を新規着信/新セッションに混入させない（IPと世代、必要なら5-tuple）。

### 3.3 仮想IP/世代/回収

- 共有 `Ipam`/`SessionRegistry` の固定/動的、per-user 1、セッション/世代、解放/再利用を利用。Charlie の再接続で同一IPが再利用されても、旧セッションのフロー/タスク/ソケット/バッファ/TUN状態は新セッションに引き継がない。
- TUN のアドレス/ルート/デバイスはセッションまたは明示的なライフサイクルに合わせ、切断時に確実に解除/回収。TUN fd/read/writeタスク/キュー/タイマー/フロー表の所有者を明確にし、停止時は順序（ゲートclose→ルーター解除→フロー/ソケット終了→TUN閉じ）で回収。無限待ち/ビジーループ/無制限キューを禁止。
- 再接続/IP再利用の試験で、旧世代の応答が新セッションに届かないこと、旧TUN状態が残らないことを確認。

## 4. MTU/断片/エラー

- TUN MTUとMRU/ MSSを整合。TCPは既存スタックのMSS/クローズ処理に委譲し、自作再構成はしない。UDPはデータグラム境界維持。
- フラグメントはv0.1で明示破棄（ACL迂回防止）。必要に応じて送信元へICMP Frag Needed/TTL超過/到達不能をRFCに沿って返す（仮想ルーター自身が返すものと外部Ping SocketのEcho Replyを混同しない）。
- 未対応/拒否は規格に従いfail closed。未対応プロトコルを黙って受諾しない。外部ICMPはEcho Request/Replyのみ、Ping Socket不可なら成功を返さない。

## 5. 資源/上限/セキュリティ

- 全体/接続/フロー/TUNタスク/キュー/バッファ/時間/ログの上限。未認証/認証試行/フロー/ICMP同時数/頻度を有限に。超過は拒否/破棄（fail closed）。
- 認証/Crypto Binding/IPCP完了前のIPデータ送受信を禁止。IP詐称/未割当IP/世代不一致/禁止宛先/不正長/チェックサム/Type/Code/フラグメントを拒否。定時間比較/秘密消去/秘密をログに出さない。
- TUNの許可/拒否、ACL、deny優先、フォールバック禁止。ソケット生成/送信直前にもポリシー検証（内部検証だけに依存しない）。

## 6. 試験/合格条件（U3）

- 6方向（A↔B, A↔C, B↔A, B↔C, C↔A, C↔B）× TCP/UDP = 12セル。各セル独立新規接続、データ完全一致、half-close、拒否、タイムアウト、切断/再接続、IP再利用/旧世代混入なし、資源/FD/タスク回収。
- 受動/能動を分離して評価。既存接続の応答/既存セッションの再利用を成功に数えない。内部TCP/UDP/ICMP Echoが外部ソケットを生成しないこと、許可通信だけが外部ソケットを作ることを確認（T05-T09/T13-T17の考え方）。
- 隔離 `unshare -Urn`/専用worktree/target/ポート/証跡。実対向と模擬/ハーネスを区別。TUN mechanics smoke（3/3）はharness/feasibilityのみで、U3実機PASSではない。
- 合格: 全12セルが実測/隔離実測でPASS、データ一致/回収/上限/旧世代拒否を確認。FAIL/BLOCKED/NOT RUNを厳密に。モック成功だけを実機互換/正式採用にしない。正式採用は別レビュー。

## 7. 候補/代替（並行実装しない）

1. 既存 `tun2socks` 系上流の再利用（TUN→TCP/UDP変換）＋WSTP Client Core。再利用範囲/保守性/特権/経路/MTU/回収を評価。
2. クライアントTUN＋smoltcp（受動/能動の明示分離）＋WSTPフロー変換。実装規模/資源/TCP-UDP/送信元IPを評価。
3. 既存WSTP L4の拡張（受動配送/acceptブリッジ）でTUNを介さない方式（U0 PoC-3のBLOCKED再評価）。
4. `netstack-smoltcp` 直接IP（TUNなし生IP）をTUNに接続する方式（TUN生成/特権/経路の評価）。
- 各候補の採用/保留/BLOCKED理由を記録し、1つに決める。複数バックエンドの並行実装はしない。TUNはクライアント側の明示特権/オペレータ管理経路であり、サーバーの非特権性/単一静的バイナリ/カーネル非依存のVPN処理を壊さない。

## 8. 非目標

- サーバーTUN/TAP、IPv6/IPv6CP、L2ブリッジ/Ethernet/ARP/DHCP/VLAN/ブロードキャスト/マルチキャスト、PPTP/L2TP/OpenVPN/WireGuard等、EAP/PAP/CHAP-MD5/MS-CHAPv1/RADIUS/LDAP/PAM/AD、パスワード変更、MPPE/PPP圧縮/Multilink、シリアルHDLC、外部着信/ポートフォワーディング、任意IPプロトコル、ICMP Echo以外の透過中継、traceroute互換、Web管理/プラグイン/クラスタ/ACME取得。
- Windows標準クライアントのTUNは後続（U3 PoCはLinux）。Windows SSTPのSSTP側機能とは独立。

## 9. 次の判断

1. 候補1-4の比較評価（再利用範囲/特権/経路/MTU/回収/資源/Windows影響）を実測/文書で確定。
2. WSTP Client Core の受動accept/フローキー/世代のインターフェースを既存APIで確認し、単体/隔離ハーネス（TUN mechanics smokeの延長）を整備。
3. ABC 6方向の実対向/模擬を区別し、NOT RUN/BLOCKEDと解除条件を記録。実装前に範囲/プロトコル/ACL/資源/回収をレビュー。正式採用は別レビュー。