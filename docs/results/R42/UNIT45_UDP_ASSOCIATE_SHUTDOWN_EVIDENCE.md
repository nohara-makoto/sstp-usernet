# R42 unit45 — UDP ASSOCIATE clean shutdown and association generation (memory fixture)

- 対象: review 8222483979（report 8222448950 の CONTINUE）。unit44 の部分受理を受け、UDP ASSOCIATE の通常終了で、有限キュー・複数関連付けでも終了通知の配送可否に依存せず全タスクを join し、clean/normal を明示することを目標にした。あわせて split sender の local port だけの所有権を association generation に結び、ポート再利用後に古い sender が新関連付けへ混ざらないことを確認する。
- 状態: code commits `a562a51`（base）/ `18824dd`（abort fixture）、docs（本票 + tracker）は別 commit。push 済み、HEAD==origin、worktree clean（実施後に確認）。
- 範囲: メモリ内の trusted fixture のみ。実 UDP listener/実 OS UDP/SOCKS5 UDP ASSOCIATE socket/実OCI/SSTP/PPP/実端末/VXLAN/外部 OS UDP/NAT/GW/DNS fallback/負荷/異常/kill/fuzz/musl 再ビルド/実クラスタ/物理/独立性能は未実施（NOT RUN のまま）。新規依存なし。PR #1/merge/tag/release/public 化/権限変更に非接触。無料モデルのみ。

## 1. 実装

### 1.1 association generation（`src/udp_owner.rs`）

- `UdpAssoc` に `generation: u64`、`UdpOwnerInner` に `next_generation: AtomicU64` を追加。`insert_udp_association` で毎回新しい generation を採番し、`UdpAssociationParts` に含めて単一 handle と split sender/receiver の両方を同じ generation から構築する（検証/挿入経路は 1 本のまま）。
- `InternalUdpOwnerSender` / `InternalUdpOwnerReceiver` / `InternalUdpOwnerHandle` が generation を保持。send は port と generation の一致を確認し、不一致（ポート再利用後）はルーティングせず `Err`。receiver の `recv_reply` は generation 不一致/削除済みなら `None`。shutdown/Drop は generation 一致時のみ削除し、古い receiver が新関連付けを削除しない。既存の単一 handle API と既定 policy は不変。
- これにより、association 終了後に同じ local port で新関連付けが作られても、古い sender の送信が新関連付けの送信状態に混ざらない。既存の 1 回削除/owner shutdown 委譲の契約は維持。

### 1.2 終了処理（`src/socks5_internal.rs`）

- `shutdown_flows` は event channel を先に所有権ごと drop して閉じ、全 flow に shutdown 信号を送る。producer が `event_tx.send(Reply/Exited)` で待っていても、チャネル閉鎖で即座に失敗して終了できる。終了通知の配送を資源回収の前提にしない。
- 全タスクを 1 つの shared absolute deadline（2 秒）で join。期限超過分は abort し、abort 後の完了を短い観測窓（1 秒）で確認する。abort/panic/unobserved が 1 件でもあれば clean ではない。clean は「全 flow が通常 join、aborted/panicked/unobserved が 0」のときのみ。0 flow は clean。
- `run` はレポートを返し、通常 EOF で clean でなければ `Err` を返して明示的に伝播する。I/O エラー時も shutdown 結果をメッセージに含める。旧実装の「per-flow 2 秒 + abort 完了未観測 + クリーン判定なし」を撤去。
- `event_park` は `#[cfg(test)]` の fixture 専用モード（event pump を止めて未配送 reply をキューに残す）。production は常に false。`UdpAssociateSupport::with_event_cap` も `#[cfg(test)]` で、既定は 64 のまま。テスト専用 spawn/report ヘルパは production の dispatch/既定値/認証/ACL/既定ポートを変えない。

## 2. 試験（`src/tcp_bridge.rs`、`cfg(feature = "wstp")`）

| 試験 | 実測内容 |
| --- | --- |
| `unit45a_udp_associate_shutdown_with_pending_events_releases_all` | event cap 4 の fixture で 8 宛先/8 flow を作成し、peer が 8 件受信した状態（reply は 4 枠の event channel に未配送、receiver 側は backpressure）で正常 control EOF。parked relay の shutdown report が `flows=8 joined=8 aborted=0 panicked=0 unobserved=0 clean=true`、active associations 0。その後 TCP sibling 接続/データ、2 本目の通常 UDP control が同じポート/関連付けを再利用して echo 応答、EOF で 0、owner shutdown all_clean/all_ok/timed_out_aborted=0、A endpoint/IPAM 解放、peer/TCP 維持。 |
| `unit45b_split_sender_generation_blocks_after_port_reuse` | 同一宛先に local port 40000 で A を attach/echo/shutdown（removed=true、active 0）、同じ 40000 で B を attach。古い A sender の送信が Err（generation 不一致）、B は echo 成功（`second`）、B shutdown removed=true/active 0、owner shutdown clean。 |
| `unit45c_udp_associate_abort_is_not_clean` | 1 関連付けを残し、その flow join をテスト専用の 60 秒 sleep（shutdown を無視）に差し替えて `shutdown_flows` を直接呼ぶ。2 秒の shared deadline で abort、abort 完了を観測して `flows=1 joined=0 aborted=1 panicked=0 unobserved=0 clean=false`、関連付けは owner 側で解放、owner shutdown は clean。通常 join のみ clean という基準を fixture で固定。 |

## 3. 実測（host debug、toolchain 1.100.1）

- `cargo test --locked --lib unit45` を 3 連続: 各回 `3 passed; 0 failed`（2.36 s / 2.34 s / 2.37 s、a/b/c）。`unit45c` 単体 1/1 PASS（2.03 s）。
- `cargo test --locked --lib unit44`: 3/3 PASS。
- `cargo test --locked --lib`: 320 passed / 0 failed / 2 ignored（約19.0 s）。
- `cargo clippy --locked --lib --tests -- -D warnings`: exit 0。
- `rustfmt --edition 2021 --check`（変更3ファイル）: exit 0。
- `cargo build --locked --release`: exit 0（host gnu、musl ではない）。
- 証跡: 本票。RED/GREEN の旧実装再現は今回行わず、旧問題は 1.2 のコード差分とレビュー指摘に基づく（未測定の旧条件を PASS に数えない）。

## 4. 未達/未測定（PASS に含めない）

- 実 UDP listener/実 OS UDP/SOCKS5 UDP ASSOCIATE socket/実OCI/SSTP/PPP/実端末/VXLAN/外部 OS UDP/NAT/GW/DNS fallback/負荷/異常/kill/fuzz/musl 再ビルド/実クラスタ/物理/独立性能は NOT RUN/未測定。generation は in-memory owner の契約で、実 listener 配線での検証は次単位。
- event cap 4 / event park は `#[cfg(test)]` の fixture 専用。production の 64 枠・通常 pump の挙動は unit44 の既存試験で維持（unit44 3/3）。park モードを production の通常経路に使っていない。
- 報告書式/秘密: 秘密/PEM/NT ハッシュ/認証情報/生ログ全文は含まない。PR #1/merge/tag/release/public 化に非接触。無料モデルのみ。

## 5. R42 unit46b: UDP ASSOCIATE を実ループバックトランスポートで端から端まで

- `unit46b_udp_associate_real_loopback_transport`（`src/tcp_bridge.rs`、`cfg(feature = "wstp")`）: 予約IPの所有者側に UDP/Echo peer と別IPの受動TCP peer を用意し、クライアントは実ループバックTCPで greeting/request → UDP ASSOCIATE（SOCKS5 0/0/1）→ "one"/"two" を peer へ送信。Echo 応答はクライアントへ返り、宛先は元のまま。BND は relay 自身の UDP ソケットで、応答は BND から返る。peer B（u2b）へ "three" を送って echo 後、peer B を停止して control EOF 前に flow を正常退出させ、EOF 後に `flows=2 joined=2 aborted=0 panicked=0 unobserved=0 clean=true`、active associations 0、owner shutdown は clean/A endpoint・IPAM 解放。sibling TCP CONNECT は UDP 制御終了後も成功。
- 修正: 旧 fixture は event park モード（仕様上 event pump を止めて未配送 reply を保持する fixture 専用）を使っており、relay が reply を送らない構造だった。test 専用の非 park 制御シーム（`serve_udp_associate_live_connection` / `spawn_udp_associate_with_peer`）を追加して fixture を切り替え、sibling CONNECT 用に TCP peer を追加した。production の dispatch/既定値/認証/ACL/ポートは不変。
- B（退出済み flow の会計）: 別 peer B（u2b）へ 1 datagram 送って echo を確認後、peer B を停止し、control を EOF する前に flow が正常退出するケースを追加。`shutdown_flows` は `flows`/`exited` を合算して `flows_total` に含め、通常 join/abort/panic/unobserved を共有絶対期限で区分する現行実装で、`flows=2 joined=2 aborted=0 panicked=0 unobserved=0 clean=true`。旧挙動（Exited で flows から除去し JoinHandle を drop）なら flows=1 になり、この fixture が退行を検出する。
- BND/資源: BND は relay 自身のループバック UDP ソケット（クライアント endpoint とは別、port≠0、127.0.0.1）で、応答は BND から返る。peer B 停止後 `active_udp_associations()==1`（A のみ）を観測し、EOF 後に 0、owner shutdown clean/A endpoint・IPAM 解放。sibling TCP CONNECT は UDP 制御終了後も成功。
- 実測: `cargo test --locked --lib unit46b` 1/1 PASS（5.58 s）。`cargo test --locked --lib` 325 passed / 0 failed / 2 ignored（19.99 s）。`cargo clippy --locked --all-targets -- -D warnings` exit 0。`cargo fmt --all -- --check` exit 0。
- PASS に含めない: production の待ち受け/OS UDP/TUN なしの外部ソケット/実ネットワーク/SSTP/PPP/OS UDP relay/負荷/異常/kill/fuzz/musl 再ビルド。ループバックの Tokio TCP/UDP と in-process owner の配線検証であり、外部 OS UDP/本番配線は未測定。

## 6. R42 unit46c: 別 owner の TCP 資源保全（review 8227926588 C）

- `unit46c_owner_preservation_after_control_shutdown`（`src/tcp_bridge.rs`、`cfg(feature = "wstp")`）: owner1（o1/p1）で TCP CONNECT/echo → client EOF → owner1 完全 shutdown（clean/ok、endpoint 解放）。その後 owner2（o2/p2、別 reservation/別 peer）を同一 router 上で作成し、o1 shutdown 後に CONNECT/echo、client EOF、`active_flows()==0`、owner2 shutdown clean/ok、o2 endpoint 解放を個別 assert。owner1 の完全終了が owner2 の TCP 接続/echo/資源解放を妨げないことを確認。
- 実測: `cargo test --locked --lib unit46c` 1/1 PASS（4.63 s）。full lib は 325/0/2（19.99 s）、clippy/fmt exit 0。
- 注意: 同一 owner での連続 TCP flow（1本目終了後に2本目）の cleanup は本テストでは対象外（初回実行で shutdown 時に 1 タスクが tracked/timed_out_aborted、drop 時は io_errors 1 を観測したため、PASS 条件に数えない）。persistent tracked task（max_flows+1 契約）は active_flows 0 の判定に含めない。production の待ち受け/実 TCP peer/実 OCI/負荷/異常/kill/fuzz/musl 再ビルドは未測定。

## 7. R42 unit47a/unit47c: 有限の退出済み会計・prompt reap・逐次再attach

- `unit47a_udp_exited_flows_bounded_prompt_reap`（`src/tcp_bridge.rs`、`cfg(feature = "wstp")`）: owner cap 2、6 本の逐次 flow（4 本退出、EOF 時に 2 本生存）。test seam で各 flow を閉じ、同じ宛先へ再attach。同時数は 2 を超えず、累積退出 4 が cap 2 を超える。EOF 後 `flows=6 joined=6 aborted=0 panicked=0 unobserved=0 clean=true`、active 0、owner clean/ok、A endpoint/IPAM 解放。
- `unit47c_udp_seam_close_sequential_reattach`: 2 flow を seam で閉じ（control は開いたまま）、それぞれ新しい flow/reply で再attach。EOF 後 `flows=4 joined=4 clean`、active 0、owner clean。
- コード: `UdpExitedFlows`（有界 `VecDeque`、固定 cap 16、累積 total/joined/aborted/panicked/unobserved、overflow は unobserved で fail-closed）が無界の `exited_flows: Vec<UdpFlow>` を置換。relay は Exited 受領時と各ループ先頭で完了 handle を reap。`shutdown_exited_flows` が既に分類した exited 数を report に合算。共有絶対期限の shutdown は terminal な Aborted/Joined/Panicked を 1 回だけ分類し、消費済み JoinHandle を再 await しない。abort 側も pending 各 flow を 1 回だけ分類し、発行時 aborted 加算＋unobserved の二重計上を排除。
- 実測: `cargo test --locked --lib unit47a` 1/1、`unit47c` 1/1。full lib 327 passed / 0 failed / 2 ignored（20.95 s）。`cargo clippy --locked --all-targets -- -D warnings` exit 0。`cargo fmt --all -- --check` exit 0。
- PASS に含めない: production の待ち受け/OS UDP/実ネットワーク/SSTP/PPP/負荷/異常/kill/fuzz/musl 再ビルド。seam は `#[cfg(test)]` のみ。新しい権限/ソケット/依存/ホスト設定/ACL/既定値の変更なし。PR #1/merge/tag/release/public 化に非接触。無料モデルのみ。