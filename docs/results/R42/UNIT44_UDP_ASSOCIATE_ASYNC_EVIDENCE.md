# R42 unit44 — UDP ASSOCIATE async datagram relay (memory fixture)

- 対象: review 8217070654（report 8217051382 の CONTINUE）。unit43 (e7175f2) の部分受理を受け、`UdpAssociateRelay::run` の 1 宛先 1 datagram 1 応答（送信ごとに `recv_reply` を 5 秒待つ）設計を、宛先ごとの受信タスクと共有の有限イベントチャネルへ変更。送信と受信を独立させ、1 方向 flow・複数 datagram・複数応答・制御 EOF の回収を実装。
- 状態: code commit `5893047`（parent `1431405043f5932ec32ff27bbd729a23b63f6c0b`）、push 済み、HEAD==origin、worktree clean（実施後に確認）。docs（本票 + tracker）別 commit。
- 範囲: メモリ内の trusted fixture のみ。実 UDP listener/OS UDP/SOCKS5 UDP ASSOCIATE socket/実OCI/SSTP/PPP/外部/TUN/VXLAN/負荷/異常/fuzz/musl 再ビルド/実クラスタ/物理は未実施（NOT RUN のまま）。新規依存/新規 OS socket/待受/認証/issuer/ACL/既定値/ホスト設定/外部到達の変更なし。

## 1. 実装（製品コンポーネント、listener 配線なし）

`src/udp_owner.rs`:
- `InternalUdpOwnerSender`（cloneable・send-only）と `InternalUdpOwnerReceiver`（reply channel 所有＋shutdown/drop で 1 回だけ association 削除）を追加。`insert_udp_association` に検証/挿入を集約し、`attach_udp_to_inner`（単一 handle）と `attach_udp_split_to_inner`（sender+receiver）が同じ挿入結果から構築（`Drop` 実装型からのフィールド移動を避け、検証経路は 1 本）。`UdpOwnerInner::max_associations()` を追加。既存 handle の `send`/`recv_reply`/`shutdown`/Drop 契約は不変。
- `InternalUdpOwnerReceiver::shutdown` は infallible で `UdpOwnerAssocShutdown` を返す（removal は失敗しない）。単一 handle の `Result` 署名は既存互換で維持。

`src/common_owner.rs`:
- `InternalCommonOwner::attach_udp_split`（cap/closed 検査の後に split 形で attach）と `max_udp_associations()`（cap 事前チェック用）を追加。

`src/socks5_internal.rs`:
- `UdpAssociateRelay`: `flows: HashMap<SocketAddr, UdpFlow>`（`InternalUdpOwnerSender` + 受信タスクの `JoinHandle` + shutdown 通知）と共有の `mpsc::UdpFlowEvent`（容量 64: `Reply(dst, payload)` / `Exited(dst, counters)`）。
- データフレーム: 宛先が未作成なら `spawn_flow`（cap 事前チェック → local port 探索 1024 → `attach_udp_split` → タスク起動）。作成できたら**応答を待たずに** `flow.sender.send(payload)`。cap 到達/port 枯渇はその datagram を破棄して制御を継続（RFC 1928 §7 に UDP 応答はない）。
- 受信: 各タスクが `receiver.recv_reply()` を独立に回し、`Reply(dst, payload)` を共有チャネルへ。relay は宛先タグ付きで 10 バイト RFC 1928 §7 ヘッダー（RSV 2/FRAG 1/ATYP 1 + ADDR + PORT）を組み立てて transport へ書く。1:1 仮定なし・5 秒待ちなし（`UDP_ASSOCIATE_REPLY_TIMEOUT` を削除）。
- 制御 EOF/エラー時: 全 flow に shutdown 信号 → 各タスクが `receiver.shutdown()` で association を 1 回だけ削除し `Exited` を報告 → join（`UDP_FLOW_SHUTDOWN_GRACE` 2 秒、超過は abort。abort 時は receiver Drop で削除）。その後 shared owner/IPAM は owner shutdown に委ねる。exit イベントは drain。
- `spawn_flow` は cap 到達を port 探索の前に判定（cap 満杯時の 1024 試行を回避）。local port 衝突のみ 1024 まで再試行。
- `src/tcp_bridge.rs`（テストヘルパー）: `UdpPeerMode { Echo, Silent, EchoBurst }` と `spawn_udp_peer_mode` を追加（既存 `spawn_udp_peer` は Echo）。unit43 の close 後 attach を **許可済み 12345 + 別 local port 40001** に修正（拒否理由が close であることを明確化）。

## 2. RED → GREEN

RED（`git checkout -- src/socks5_internal.rs` で旧 1:1 relay に戻す。テストは新 tcp_bridge のまま）:
- `unit44a`: 最初の silent datagram 後に echo 応答が 2 秒で deadline（旧実装は 5 秒 `recv_reply` 待ちで control 終了）。
- `unit44b`: 同上（silent + echo 後の echo-1 応答が deadline）。
- `unit44c`: cap 到達前提が再現せず active 0（旧実装は制御終了/1:1 待ちで状態が異なる）。

GREEN（新 relay）: `unit44a/b/c` 3/3 PASS。

## 3. 試験（実コマンド、host debug、toolchain 1.100.1）

`src/tcp_bridge.rs`, `cfg(wstp)`:

| 試験 | 実測内容 |
| --- | --- |
| `unit44a_udp_associate_async_independence_and_burst` | silent peer へ `oneway-1`（応答なし）→ 同一 control で echo へ `echo-1` が 2 秒以内に返る（1:1/5 秒設計では失敗）。echo へ 3 datagram（m1/m2/m3）を先行送信 → 3 応答（各 10 バイト + payload、宛先タグ一致、payload 集合一致）。burst peer（1 受領で 2 返信）へ `b1` → 2 応答。assoc 3 共存、TCP CONNECT が UDP 3 フローと双方向共存、control EOF で 3 assoc 解放（active 0）、TCP 継続、owner shutdown `all_clean/all_ok`、spawned/completed_ok=2、io_errors/panics/timed_out_aborted=0、shutdown 時 assoc 0/removed 0、A endpoint/IPAM 解放、B ピア生存。 |
| `unit44b_udp_associate_eof_release_and_reuse` | control1 で silent（oneway-1）+ echo（echo-1）、TCP 接続を確立 → control1 EOF で silent/echo の 2 assoc が 2 秒以内に active 0、TCP 継続。control2 が同じ宛先（silent:12346 / echo:12345）を新しい local port で再使用し、oneway-2/echo-2 が通る（stale state なし、silent ピアの観測 2 件）。全 control 終了後 owner shutdown で assoc 0/removed 0、`all_clean/all_ok`、spawned/completed_ok=3、A endpoint/IPAM 解放、B ピア/TCP 登録維持。 |
| `unit44c_udp_associate_cap_drops_without_closing_control` | `max_associations=2`。b1/b2 で cap 到達（active 2）後、b3（許可済み）へ送信 → 応答なし・peer3 到達なし・active 2 のまま、control は生存して b1 へ送ると応答（cap 到達は datagram 破棄で制御継続）。EOF で 2 assoc 解放、owner shutdown `all_clean/all_ok`、assoc 0/removed 0、A 解放、B ピア生存。 |

実測:

| 試験 | 実測 |
| --- | --- |
| `cargo test --locked --lib unit44` | 3/3 PASS（44a/44b/44c） |
| `cargo test --locked --lib unit4` | 8/8 PASS（unit40、unit41 ×2、unit42、unit43、44a/b/c） |
| `cargo test --locked --lib` | 317 passed / 0 failed / 2 ignored（+3 unit44） |
| `cargo clippy --locked --all-targets -- -D warnings` | exit 0（変更後、fmt 適用後） |
| `cargo fmt --all -- --check` | exit 0 |
| `cargo build --locked --release` | exit 0（host gnu、musl ではない） |

## 4. 未達/未測定（PASS に含めない）

- 実 UDP listener/実 OS UDP/SOCKS5 UDP ASSOCIATE の実 socket/実OCI/SSTP/PPP/実端末/VXLAN/外部 OS UDP/NAT/GW/DNS fallback/負荷/異常/kill/fuzz/musl 再ビルド/実クラスタ/物理/独立性能は NOT RUN/未測定。メモリ fixture のみ。実通信の認証 scope は未解決で、no-auth fixture を本番認証根拠にしない。
- 共有 event チャネル（64）満杯時は producing task が backpressure（黙った drop なし）。per-flow の送信キューは持たない（relay が owner へ直接送る）。受信はタスクごとに独立。
- association cap 到達時の datagram 破棄は RFC 1928 §7 に UDP 応答がないため意図的（制御は継続、TCP/他 flow は維持）。制御を落とす旧挙動は変更。
- 制御 TCP 上の追加コマンド/不正 datagram の細かい RFC 適合は fixture の正常境界のみ（unit42/43 の既存記述を維持）。
- 報告書式/秘密: 秘密/PEM/NT ハッシュ/認証情報/生ログ全文は含まない。PR #1/merge/tag/release/public 化に非接触。無料モデルのみ。