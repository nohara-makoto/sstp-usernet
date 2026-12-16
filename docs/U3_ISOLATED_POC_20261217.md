# U3 隔離PoC 実装状況（2026-12-17）

- 状態: 隔離ハーネス実装/合格（mock/isolated）。実WSTP Client Coreの受動acceptは未実装のため **BLOCKED**。ABC 6方向は **NOT RUN/BLOCKED**（実対向/戻り経路なし）。正式採用は別レビュー。
- 対象: Charlie（Linux WSTP TUNクライアント）側のTUN/IP/ライフサイクル性質を、隔離netnsでモックトランスポートにより確認する。製品コード/プロトコル変更なし、ホスト設定変更なし、自作TCP/IP/暗号/恒久forkなし。

## 1. 実施したPoC（隔離ハーネス）

`harnesses/u3_isolated_poc.py`（`unshare -Urn` 内で実行、TUN mechanics smokeは維持）:

- A. TUN UDPメカニクス: 双方向エコー（1/1400/2048バイト、MTU 3000で境界含む）、フロー表（送信元ポート）による資源上限（超過拒否）、アイドル/キャンセル時の回収。**合格**。
- B. IPライフサイクル: 別TUN/サブネット（10.200.1.1/30）で新アドレスのフローが成立、旧世代のフローキーは拒否、新ポートは成立（IP再利用/旧世代混入なし）。**合格**。
- C. モックトランスポート（TUNなし）: TCP half-close（write-close後もread可）、世代不一致の拒否（fail closed）、現行世代のサービス、フロー上限（4/2）。**合格**。
- 実行: `unshare -Urn -- python3 harnesses/u3_isolated_poc.py` → 3/3グループ合格、`NON-CLAIM`明示（実WSTPコア/ABC 12セル/製品正式採用ではない）。モック成功を実機/ABC PASSに数えない。

## 2. まだBLOCKEDの理由（受動着信）

`docs/U3_WSTP_CLIENT_CORE_API_20261217.md` の通り、既存WSTP Client Coreは
「ローカルアプリ→client→serverの能動外向き」と「server側のUDP flow処理」が中心で、
**server→clientの新規フローを受理してTUN/IPへブリッジする経路/APIが未実装**。
SOCKS5/HTTP CONNECTを受動着信に流用するとローカルアプリ向けの意味/認証/フローキーが
異なるため不可。よって実対向のABC 6方向（特にC側受動）は、現行のClient Core APIでは
実施できない。必要なインターフェース（受動accept/フローキー `{session,generation,user,5-tuple}`/
世代で旧フロー破棄/認証・ACL・資源/回収）はAPI調査済（設計文書§2/§3）。

## 3. 候補/代替（並行実装しない、1つに決定する）

1. 既存 `tun2socks`系上流の再利用＋WSTP Client Core（再利用範囲/特権/経路/MTU/回収を評価）。
2. クライアントTUN＋smoltcp（受動/能動の明示分離）＋WSTPフロー変換（規模/資源/TCP-UDP/送信元IPを評価）。
3. 既存WSTP L4の拡張（受動配送/acceptブリッジ）でTUNを介さない方式（U0 PoC-2 BLOCKED再評価）。
4. `netstack-smoltcp` 直接IP（TUNなし生IP）をTUNに接続（TUN生成/特権/経路を評価）。

現行は「隔離ハーネス（上記）」で性質確認まで。実装/正式採用は候補1-4の評価と受動accept API確認後に別レビュー。

## 4. ABC 6方向（A↔B, A↔C, B↔A, B↔C, C↔A, C↔B × TCP/UDP=12セル）

- 実測: **NOT RUN**（実対向/WSTP TUN端末/戻り経路が未整備）。
- 隔離モック: 本ハーネスでC側のTUN/IP/ライフサイクル性質のみ確認（ABCの12セル成功ではない）。
- `harnesses/u3u4_matrix.py --selftest` 5/5（マトリクス/証拠チェッカーの自己試験。ABC成功ではない）。
- 解除条件: 実WSTP Client Coreの受動accept/フローキーAPI確認 → 実/隔離対向の用意 → 各セル独立新規接続/データ一致/終了/回収/旧世代拒否を実測し、`u3u4_matrix.py --check-evidence`で検証。

## 5. 次アクション

1. 受動accept/フローキー/世代のClient Core APIを既存APIで確定（推測しない）。
2. 候補1-4の比較評価（再利用/特権/経路/MTU/回収/資源/Windows影響）を文書化し1つに決定。
3. 決定後に隔離→実対向の順でABC 12セルを実測（実/模擬を厳密記録、既存応答を新規成功に数えない）。
4. 正式採用はPoCレビュー後（別承認）。master/タグ/Release/本番は別承認。