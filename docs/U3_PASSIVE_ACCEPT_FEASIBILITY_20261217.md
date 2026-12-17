# U3 受動着信 公開API 成立性検証（候補比較＋モック・ライフサイクル）（2026-12-17）

- 状態: 候補比較（研究）とモック・インターフェース/ライフサイクル試験 5/5（mock/isolated、NON-CLAIM）。実WSTP Client Coreの受動acceptは**公開API未公開→実配線 BLOCKED/NOT RUN**。正式採用は別レビュー。
- 対象: Charlie（Linux WSTP TUNクライアント）の受動着信（server→client新規フロー→TUN/IPブリッジ）。所有/管理下の隔離・localhostモックに限定。自作TCP/IP/暗号/fork/ホスト設定変更なし（モックはOSソケット+インメモリbackend）。

## 1. 必要な受動インターフェース契約（設計案、API公開前に確認）

受動acceptが公開/拡張される前提の最小契約（推測で実配線しない）:
1. **受動accept**: サーバー起点の inner-TLS/フローをクライアントで受理（能動のfactory再利用可否、認証/セッション/世代の束縛を確認）。
2. **フローキー**: `{session_id, generation, user, src_ip/port, dst_ip/port, proto}`。IP再利用時はgenerationが変われば旧フロー破棄（`deliver_if_current`相当）。5-tuple/世代で旧応答を新セッションに混入させない。
3. **TUN/バックエンドブリッジ**: 受動フロー宛てIPv4をTUN/バックエンドへ書き、戻りを同一フローへ。能動/受動を明示分離。UDPはデータグラム/フロー表、TCPはhalf-close/backpressure/タイムアウト/回収。
4. **資源/認可/ACL/回収**: フロー/タスク/キュー/バッファ/時間の上限、未認証/世代不一致/禁止宛先/フラグメント拒否（fail closed）、認証/Crypto Binding/IPCP/IPAM完了後のみデータパス。セッション終了/TUN切断/IP再利用で確実に回収（順序: ゲートclose→フロー/ソケット終了→TUN閉じ）。無限待ち/ビジーループ/無制限キュー禁止。

## 2. 候補1-4 比較（研究、選択は自己判断、正式採用は別レビュー）

| 候補 | 公開API実現性 | 既存lib互換 | TCP/UDP | 必要仕様変更 | 規模 | 資源 | 保守性 | セキュリティ |
|---|---|---|---|---|---|---|---|---|
| 1. tun2socks系上流再利用＋WSTP Core | 中（受動acceptは上流実装次第） | 要評価（無改変可か） | 上流準拠 | 受動accept/フローキー/世代橋渡し | 中 | 上流準拠+最小自作 | 中（上流依存） | 既存WSTP認証/Crypto Binding再利用、ACL/回収は統合 |
| 2. クライアントTUN＋smoltcp（受動/能動分離）＋WSTP変換 | 高（smoltcp生IP/TCP-UDP、受動はsmoltcp/ブリッジ） | smoltcp無改変可 | smoltcp | フローキー/世代/ACL/回収統合 | 大 | 高（明示/上限） | 中（自作ブリッジ） | 標準スタック、既存認証再利用、fail closed |
| 3. 既存WSTP L4拡張（受動配送/accept、TUNなし） | 高（既存L4に受動accept追加） | 既存拡張（無改変原則との整合要） | L4準拠 | 受動accept/フローキー/世代API追加 | 中 | 既存L4準拠+上限 | 高（既存近い） | 既存認証/Crypto Binding再利用、TUN特権不要 |
| 4. netstack-smoltcp直接IP（TUNなし生IP）をTUNに接続 | 中（netstack生IP/TCP-UDP） | netstack無改変可 | netstack | TUN/生IP接続/フローキー/世代 | 中〜大 | 高（netstack準拠） | 中 | 標準スタック、WSTP橋渡し統合 |

- 研究上の選択判断: 受動acceptの公開APIが既存WSTP L4に最も自然に載るか（候補3）と、smoltcpで受動/能動を明示分離できるか（候補2）をAPI/実測で比較。候補1/4は上流の受動accept API有無を確認後に評価。TUN特権/経路/MTU/回収とWindows共通化への影響で最終判断。正式採用はPoCレビュー後。

## 3. モック・インターフェース/ライフサイクル試験（`harnesses/u3_passive_accept_mock.py`）

受動acceptブリッジの契約をモック（localhost listen + インメモリbackend echo）で実装し、成立性/ライフサイクルを確認（実WSTP/ABCではない）:
- 新しい受動フローがbackendへブリッジされデータ一致 — **PASS**
- generation bump（IP/セッション再利用）後に新フロー成立 — **PASS**
- 旧generationキー拒否（generation gate）— **PASS**
- フロー上限（超過拒否）— **PASS**
- 切断/アイドル回収（reclaimed増加）— **PASS**
- 結果: 5/5 PASS（mock/isolated）。NON-CLAIM明記。既存 `u3_isolated_poc.py`（能動/TUN 3/3）と `u3_tun_smoke.py`（TUN単体3/3）は維持。

## 4. BLOCKED/解除条件と次アクション

- 実WSTP Client Coreの受動accept/フローキー/世代の**公開APIが未公開**のため、実配線/実機ABC 6方向（特にC側受動）は **BLOCKED/NOT RUN**。モックの成功を実機/ABC PASSに数えない。
- 解除条件: (a) 候補1-4の公開API/上流API有無を既存APIで確認、(b) 候補を1つに決定（研究判断/レビュー）、(c) 受動accept APIの実装/公開後に、compile/unit/lifecycle→隔離→実対向でABC 12セル実測（`u3u4_matrix.py --check-evidence`）。本モックは (c) のインターフェース/ライフサイクル性質の事前確認。
- 正式採用/新プロトコル/任意IP搬送は別レビュー。master/タグ/Release/本番は別承認。旧Soak INTERRUPTED/再開なし。秘密は記載しない。