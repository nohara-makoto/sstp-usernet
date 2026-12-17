# U3 candidate 4 Rust prototype（netstack-smoltcp passive accept）

- 日付: 2026-12-17
- 状態: 研究ブランチ `research/u3-candidate4`、スタンドアロン crate `research/u3-candidate4`。3テスト green、clippy `-D warnings` clean、fmt clean。
- 位置づけ: 受動着信の公開API実現性の**隔離プロトタイプ**。WSTP 統合、実 TUN/特権、製品 ACL/資源上限、ABC 実測ではない（NON-CLAIM）。

## 1. P3 4区分の確定（U3 受動着信）

| 区分 | 該当 | 対応/記録 |
|---|---|---|
| 外部ライブラリにAPI無し | `TcpListener` の受動 accept は公開（`Stream<Item=(TcpStream, local, remote)`）。ただし `TcpStream` に close/shutdown API が無い（0.2.5）。 | 受動 accept は可。明示 close は別課題（§4）。 |
| 自プロジェクト未実装 | WSTP 内側TLS/セッション/世代とフローキー/ACL/資源上限の統合、受動配線、明示 close/teardown、IP再利用時の旧フロー破棄。 | 製品側は未実装（BLOCKED のまま）。本試作はAPI/ライフサイクル性質のみ。 |
| 試験設備不足 | 実WSTP underlay、ABC 12セル、Windows/実クライアント TUN、本番経路。 | 未実測/NOT RUN。隔離の模擬リンクで代替（mock≠real）。 |
| 仕様判断 | 受動フローを raw IP で運ぶか WSTP フローで運ぶか、accepted stream の local/remote 順序、close 意味論（FIN/RST/明示close）、クライアント側 TUN の特権/運用。 | §3/§4 に記録。正式採用は別レビュー。 |

## 2. 第一候補の選択（候補4）

- 選択: **候補4（netstack-smoltcp 直接IP／TUNなし生IPをクライアントTUNに接続）**。
- 理由: 無改変の公開APIで受動 accept（`TcpListener`）と TCP/UDP が使える。smoltcp 直接利用で自作TCP/IP不要。バッファ/フィルタ/上限の設定点がある。AGENTS §4 の第一候補系統（netstack-smoltcp）に一致し、fork/ソース改変を避けられる。
- 不成立/制約時の代替: 候補3（既存WSTP L4への受動配送/acceptブリッジ、TUNなし。ただし既存crate拡張は「無改変/フォーク禁止」原則との整合を先に確認）→ 候補2（クライアントTUN＋smoltcpで能動/受動明示分離）。候補1/4の代替として、上流の close/受動API状況を再確認する。
- 正式採用は PoC レビュー後（別承認）。本試作は候補4の性質確認まで。

## 3. 実装と試験

`research/u3-candidate4`（`#![forbid(unsafe_code)]`、forkなし）:

- `Bridge`: netstack egress ⇔ smoltcp peer の模擬 raw-IP リンク（無制限チャネル/Mutexキュー、TUN/特権なし）。
- netstack `StackBuilder`（TCP有効/UDP/ICMP無効、MTU 1500）＋`TcpListener`（受動 accept）＋`Stack::split` の ingress/egress ブリッジ。
- 能動側は smoltcp の `tcp::Socket`（ライブラリ利用、独自TCP/IPなし）。ソースポートは試験ごとに変える（同一4-tupleの再利用を避ける）。
- テスト `tests/passive_accept.rs`:
  1. `passive_accept_handshake_and_flow_key`: ハンドシェイク、echo、flow key（サーバ:ポート／peer:ポートの5-tuple集合）。
  2. `peer_close_allows_reconnection`: ピア正常close後に別ソースポートで2本目が成立し、flow keyが新しいこと（資源回収/受付継続）。
  3. `dropping_accepted_stream_does_not_close_connection_on_netstack_0_2_5`: 特性試験。0.2.5 に close/shutdown API が無く、accepted stream の `Drop` では FIN/RST が出ず（drop後にegressフレームなし、ピアは確立継続）、3秒後も確立継続（`terminated=false`）を**現行制限として**アサート。将来の挙動変更時は意図的に更新する。

実行結果（2026-12-17、debug、`--test-threads=1`）:

```text
test result: ok. 3 passed; 0 failed
（合計 18.01s; 特性試験は3秒待ちを含む）
cargo clippy --all-targets -- -D warnings  → clean
cargo fmt --all -- --check                 → clean
```

### 観測されたAPI/実装上の事実

- `TcpListener::next()` は `(TcpStream, local, remote)` を返す。このハーネスでは `local`=peer、`remote`=server（`TcpStream::local_addr` が src を返すため）。**向きは製品統合前に確定/記録が必要**（フローキーに使う順序を仮定しない）。
- 受動 accept と echo（ピア→netstack→peer）は成立。ピア正常close後の2本目も成立（ソースポートを分ける）。
- `TcpStream` に close/shutdown が無く、`Drop` だけではソケットが閉じない（0.2.5、ハーネスで観測）。サーバー側ストリーム単位のキャンセルは、明示 close/teardown API か、スタック/ランナー停止（ abrupt）のいずれかを別途設計/検証する必要がある。**Drop をキャンセル手段として前提にしない。**
- 再接続時は4-tuple（特にソースポート）が衝突しないこと（固定ポートのままだと2本目が受付/確立しない事象を回避）。

## 4. 依存/ライセンス/制約

- 依存: `netstack-smoltcp =0.2.5`、`smoltcp =0.14.0`、`tokio`（1.x、MIT/Apache-2.0）。いずれも upstream 無改変。`Cargo.lock` をコミット。
- 本crate: `#![forbid(unsafe_code)]`、unsafe/FFI/独自TCP-IP/暗号なし。netstack/smoltcp のAPI利用のみ。
- 非主張: WSTP（内側TLS/認証/Crypto Binding/セッション/世代/IPAM/ACL）未統合、TUN/特権なし、実クライアント/ABC未実測、IPv6/ブリッジ/任意プロトコル対象外、製品の上限/バックプレッシャ/タイムアウトは未実装（試験の5秒/3秒は試験用）。
- 次アクション: (1) 0.2.5 の close/teardown 挙動を上流/現行版で再確認し、必要なら明示closeラッパまたは依存更新（無改変原則の範囲）。(2) WSTPフロー/世代/ACL/資源上限の隔離モック拡張。(3) 可能なら実対向/ABC（設備があれば）。(4) 正式採用は別レビュー。代替は候補3→2。

## 5. 参考

- 研究: `docs/U3_PASSIVE_ACCEPT_FEASIBILITY_20261217.md`, `docs/U3_WSTP_CLIENT_CORE_API_20261217.md`（既存のモック5/5・API調査）。
- 製品側: U3 受動着信/明示closeは BLOCKED/NOT RUN のまま。P0/P1のACL/CIとは独立。