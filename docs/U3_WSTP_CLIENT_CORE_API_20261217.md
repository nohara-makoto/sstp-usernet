# U3 WSTP Client Core API 調査（受動着信/フローキー）（2026-12-17）

- 状態: 調査/設計のみ。製品コード/プロトコル変更なし。U3 の実機 ABC 6方向は NOT RUN/BLOCKED のまま。
- 目的: 既存 WSTP client core が受動着信（サーバー→Charlie）とフロー/世代をどう扱えるかを、実装前にAPI/構成で確認する。推測で実装しない。

## 既存の確認結果（`wstp/src`）

- `socks5.rs`: クライアントホスト上の loopback-only SOCKS5 サーバー（`TcpListener::bind(listen)` + `accept`）。アプリ→SOCKS5→inner-TLS→WSTP server の**能動外向き**1フロー=1 SOCKS5接続=1 inner-TLS session（factory で新規ストリーム）。`max_flows` のセマフォで上限。ローカルアプリからの発信用で、サーバー→クライアントの受動着信リスナーではない。
- `http_connect.rs`: 同様の HTTP CONNECT リスナー（能動外向き）。受動着信ではない。
- `relay.rs`: サーバー側UDPの flow_id デマルチプレクス/フローごとのOS UDPソケット/ゲートウェイ/上限/回収。TCPは inner-TLS セッション単位。**サーバー側**の処理で、クライアントTUNの受動受付ではない。
- `engine_client.rs`/`engine_server.rs`: TLS/engine、per-flow の inner-TLS ストリーム生成。受動用の accept/逆方向リスナーは確認できない。
- 結論: 現行の client core は「ローカルアプリ→client→server の能動外向き」と「server の UDP flow 処理」が中心で、**server→client の新規フローを受理して TUN/IP にブリッジする経路/APIは未実装**。U0 PoC-2 受動 BLOCKED と一致。既存 SOCKS5/HTTP CONNECT をそのまま受動着信に流用すると、ローカルアプリ向けの意味/認証/フローキーが異なるため不可（勝手な再利用しない）。

## 受動着信に必要になるインターフェース（設計案、未実装）

1. **受動受付**: サーバー起点の inner-TLS ストリーム（または逆方向トンネル）をクライアントで受け付ける。既存の per-flow factory/inner-TLS を再利用できるか、認証/セッション/世代をどう束縛するかを確認。ローカルアプリ向け SOCKS5/HTTP CONNECT とは別のリスナー/ハンドシェイクにする。
2. **フローキー**: `{session_id, generation, user, src_ip/port, dst_ip/port, protocol}`（TCP/UDP）。TUN のIP/ポートと inner フローの対応を保持。IP再利用時は generation が変われば旧フローを破棄（`Ipam`/`SessionRegistry` の `deliver_if_current` 相当）。5-tuple/世代で旧セッションの応答を新セッションに混入させない。
3. **TUN ブリッジ**: 受動フロー宛てのIPv4をTUNへ書き、TUNからの能動パケットを同じフローへ戻す。能動/受動を明示分離し、UDPはデータグラム/フロー表、TCPはhalf-close/バックプレッシャ/タイムアウト/回収。内部宛ては共通ルーター、外部宛てはACL/ソケット生成前検証（既存ポリシー再利用）。
4. **資源/認証/ACL**: フロー/タスク/キュー/バッファ/時間の上限、未認証/世代不一致/禁止宛先/フラグメントの拒否、fail closed。既存の認証/Crypto Binding/IPCP/IPAM の完了後だけデータパス。
5. **ライフサイクル**: セッション終了/TUN切断/IP再利用でフロー/ソケット/タスク/バッファを回収。旧世代の応答/状態を新セッションに引き継がない。

## 単体/隔離の次アクション（実装前）

- 既存 API で「受動ストリームをどう受理するか」「inner-TLS factory を再利用できるか」「フローID/世代をどこで保持するか」をコード/仕様で確定（本メモの未確認点を潰す）。
- 純粋ロジックの単体試験: フローキー/世代一致・不一致、内部/外部分類、フラグメント/MTU、応答元確認、禁止宛先。ソケット/TUNなしで fail closed を確認。
- 隔離ハーネス: モックの受動サーバー/クライアントで TUN mechanics smoke の延長（TCP/UDP、half-close、再接続/IP再利用/旧フロー拒否）。実対向/模擬を明記。モック成功だけを U3 実機PASSにしない。
- その後 ABC 6方向（実対向があれば実測、なければ NOT RUN/BLOCKED と解除条件）。正式採用は別レビュー。

## 制約/非目標

- サーバーTUN/TAPなし、追加特権/raw/packet socket/カーネル機能/ホストrouting-FW-sysctl変更なし。TUNはクライアント側の明示特権/オペレータ管理。既存ライブラリ無改変、自作TCP/IP/暗号/unsafeなし（自作クレートは `#![forbid(unsafe_code)]`）、fail closed、疑似成功禁止。
- Windows TUNは後続。Linux musl static/Windows native の方針維持。IPv6/ブリッジ/任意IP搬送/正式採用は対象外/別レビュー。