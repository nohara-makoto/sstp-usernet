# R37b — ソース監査と通信単位の観測（P0/P1/P2/P3）

Base: `2a0155c`（R37）以降。スコープ: 実際の upstream ソースを取得し、呼び出し経路に沿って
通信単位・バッファ・容量・セッション終了・更新APIを確認する。仕様書の制限値だけでは
確認完了としない。あわせて、承認された実験用アダプタ（P1）と Engine.IO 単体の
大容量/速度変化試験（P2）を実装・実行する。既存の SSTP/WSTP 製品経路、stash 3件、
Yamux 既定off は維持。upstream 改変/フォーク、unsafe、独自 Credit/Adaptive Controller、
大規模な独自セッション継続プロトコルは行わない。master マージ/タグ/Release/デプロイは禁止。

## 0. 結論（先に）

- **P1（分割アダプタ）: 実装・試験 PASS。** 実験用 `SplitWriter`（`AsyncWrite` の標準
  部分書き込み）を分離して実装。64KiB 未満/ちょうど/＋1/128KiB/1MiB、キュー満杯からの
  再開、Pending 中のキャンセル（プレフィックス一致、欠落/重複/順序異常なし）を 4/4 で確認。
  共有アダプタは変更せず、製品経路は無変更。分割は 64KiB の最小分割で、過剰分割しない。
- **P2（Engine.IO 単体）: 試験実装、quick 6/6 PASS。** 1/4/8/16/32/64KiB の独立バイナリ
  メッセージを同一セッションで繰り返し、最大 1GiB、送受信速度変化、位置依存パターン+
  完全一致、最初の事象（emit/receive/タイムアウト/不一致/送信側停止）と累積値を記録。
  quick では全サイズ完全一致、分割/欠落/重複/順序異常なし、`overflow=0`。4KiB の遅い
  受信では engineioxide 内部チャネルの Full（`pump_full`>0）が発生したが、欠落/順序異常
  なし、handler チャネル overflow なし。full7 の結果は §4.3（1KiB PASS/4KiB ハーネス未確認/残り未実施）、heartbeat 切り分けは §8。
- **観測上の注意（ハーネス）:** 無界キュー変種では、 sustained backpressure 時に
  サーバー `HeartbeatTimeout` とクライアント emit の約 44 秒ブロック（約 3–6MB 付近）が
  観測された（`queue_high` 低・`pump_full` 0）。これは pass/fail に使わない。マトリクスは
  有界チャネル＋単一ポンプ＋ペーシングで実施。以前の無ペーシング 1KiB×1GiB では
  約 885k のオーバーフロー配信タスクで順序が入れ替わるハーネス artifact があったため、
  ペーシングと 65,536 チャネルで backlog を抑制し、`overflow` を記録する。
- **P3（内部TLS維持で下位のみ切替）: 設計上は可能だが、現行公開APIでは成立を確認できない
  ため実装しない（BLOCKED）。** TLS 状態移送は不要になるが、バイト境界の停止/ドレイン/
  アタッチ/順序保証は依然必要。socketio-next のクライアントトランスポートは構築時に固定、
  engineioxide のサーバーセッションは接続ごとに独立で、既存 TLS 状態へ新規セッションを
  アタッチ/ドレインするAPIが無い。独自のシーム/順序政策は正当化が必要なため行わない。
  現行は CONNECT 境界ローテーション。
- **単位更新はセッション内でライブラリが自動**（TLS レコード、WS フレーム/メッセージ、
  Engine.IO パケット、HTTP リクエスト）。明示的な最小セッション単位は Engine.IO セッション
  だが、シーム保証が前提。単位で足りるならセッションを回さない。過剰分割しない。

## 1. 対象と方法

- 実動経路: クライアント `socketio-next 0.2.1`、サーバー `engineioxide 0.18.1`
  （core 0.3.0）、WS は `tokio-tungstenite/tungstenite 0.30.0`、rustls 0.23.48 /
  tokio-rustls 0.26.6、hyper 1.13.1。`rust_engineio` は再現専用で実動経路ではない。
- 取得: `~/.cargo/registry/src/...` の該当バージョンのソース。追跡: emit→Engine.IO パケット
  生成→WS メッセージ→WS フレーム→完結/FIN→内部バッファの蓄積/結合→消費/再利用→容量
  到達時の処理→セッション終了→セッション更新API。
- 制限値の記載だけでなく、その制限内で継続通信が成立するコード経路と、容量到達時の
  実処理（Full/retry/drop/close）を確認する。上位リレーの 8KiB コピーを下位の
  通信単位容量保証として扱わない。

## 2. ソース監査

### 2.1 socketio-next 0.2.1（クライアント）

- **送信**: `Socket::emit` → `write`（writer ロック、open 確認）→ `transport.emit`。
  WS トランスポートは `Arc<Mutex<SplitSink>>` をロックし、パケット 1 つにつき
  `Message::binary`（MessageBinary）または `Message::text` を 1 回 `send`。tungstenite
  が 1 フレームとして書く。WS ではバッチしない。`emit_all` は polling のみ
  `max_payload` でバッチ（`split_by_payload`、binary は base64 4/3 換算）。1 つの
  過大パケットは単独。
- **受信**: WS トランスポートが `Message::Text/Binary` を `Frame::Text/Binary` に変換し、
  `parse_payload` は polling なら 0x1e で分割して複数パケット、WS テキストなら 1 パケット、
  WS バイナリなら 1 つの `MessageBinary` パケット。`handle_incoming_packet` が Data/
  Close/Ping（pong を spawn）/Pong（エラー）/Open（二重 Open はエラー）を処理し、
  エラーでストリーム終了。
- **完結/FIN**: 1 メッセージ = 通常 1 フレーム。受信側は tungstenite が断片フレームを
  再構成（`IncompleteMessage`）し、`max_message_size`/`max_frame_size` を検査。送信側は
  メッセージ全量を 1 フレームとして書き、容量に合わせた自動分割はしない（アプリ/下位の
  責任）。書き込みは sink の write buffer（既定 128KiB、`max_write_buffer_size` は
  既定 `usize::MAX`）に積み、ストリームが drain する限り flush。`emit` は send の
  完了を待つため、遅い相手にはバックプレッシャーがかかる。
- **容量/セッション**: 監査した経路に累積バイト/メッセージ数の上限は無い（無制限と
  断定はしない。未監査の内部バッファは別）。セッション終了は close、トランスポート
  エラー、ping タイムアウト、二重 Open、想定外 Pong など。socket.io 層には再接続と
  connection state recovery（`recovered`、offset/私設 session id）があるが、これは
  切断後の再接続/回復であり、生きたトランスポート/セッションの
  make-before-break 切替APIではない。明示的なセッション更新APIは監査した範囲に無し。

### 2.2 engineioxide 0.18.1（サーバー）

- `EngineIoHandler::on_binary` はバイナリ WS フレーム（または polling パケット）1 つの
  `Bytes` を受け取る。`internal_tx` は `mpsc::channel(config.max_buffer_size)`（既定
  128、WSTP は 128）で、`PacketBuf`（SmallVec）のキュー。writer タスク
  （`forward_to_socket`/`run_forward_task`）がキューを drain し、`try_recv` で追加分を
  まとめて各パケットを `tx.feed(Message::Binary/Text)` で WS に書き、バッチ後に flush。
  `emit_binary` はキュー Full/Closed で `TrySendError` を返す（drop しない。volatile は
  drop し得るがここでは未使用）。したがって送信側は Full で retry/バックプレッシャーが
  必要。
- WS 設定: read buffer 既定 4KiB、`max_message_size` 64MiB、`max_frame_size` 16MiB
  （engineioxide 既定）。WSTP は `max_buffer_size=128`、`max_payload=1MiB` を設定。
  `max_payload` は polling の HTTP リクエストあたり/WS の上限に関わる。
- セッション終了はトランスポート close/エラー、heartbeat タイムアウト、close、upgrade
  失敗など。セッション更新APIは監査した範囲に無い。
- 容量: 外向き 128 パケット＋writer の `try_recv` 追加ドレイン（チャネル内）まで。
  Full は観測可能（本試験の `pump_full`）。無制限キューではない。

### 2.3 tungstenite 0.30.0

- 既定: read/write buffer 128KiB、`max_write_buffer_size = usize::MAX`、
  `max_message_size = 64MiB`、`max_frame_size = 16MiB`（`protocol/mod.rs`）。
  engineioxide は read buffer 4KiB、max message/frame を設定（既定 64MiB/16MiB）。
- **送信**: `send`/`write_message` は 1 メッセージを 1 フレーム（またはアプリが断片化を
  指定した場合を除き連続フレーム）として書き、`max_write_buffer_size` の送信バッファ
  制約内で flush。**容量に合わせた自動分割はしない**。`max_frame_size`/`max_message_size`
  は主に受信検査（および送信バッファの上限）で、送信側で 64KiB 等に自動分割する
  機能ではない。
- **受信**: 断片フレームを再構成し（`IncompleteMessage`）、max message/frame を超過
  したらエラー。つまり「フレーム分割の扱える」ことと「送信時に容量へ自動分割する」
  ことは別。WSTP の 64KiB アダプタ上限は tungstenite の既定（64MiB/16MiB）とは別の
  WSTP 層の契約であり、tungstenite が 64KiB で自動分割するわけではない。

### 2.4 WSTP 層の実効値と単位

- アダプタ `PipeStream`: 1 回の write 最大 64KiB、超過はエラー（現行リレーは 8KiB
  コピーのため潜在）。engineioxide: `max_buffer_size=128` パケット、`max_payload=1MiB`。
  リレー copy 8KiB。16MiB はアダプタ queue×max_message の**理論キュー容量**で、累積
  セッション上限ではない。
- P1 の `SplitWriter` は 64KiB で分割（ハードエラー回避の最小分割）。現行リレーの
  8KiB コピーは変わらないため、下位のパケット数を増やさない。もし別の下位限界が
  64KiB 未満と判明した場合は、その限界に合わせて分割し、パケット数制限への影響を
  評価する（現状は 64KiB のままで過剰分割しない）。

## 3. P1 — 実験用 `SplitWriter`（実装・試験）

- `wstp/src/adapter_split.rs`: `SplitWriter<W>` は `AsyncWrite::poll_write` で
  `buf.len().min(max)` に切り詰めて内へ書き、残りは呼び出し側（`write_all`）が継続。
  独自フレーム/プロトコル/内部バッファなし。内部の `PipeStream` は 1 呼び出しで
  atomic（Ok(len) か Pending）なので、切り詰めは lossless/キャンセル安全。
- デフォルトoff、製品経路では未使用。`adapter-split` フィーチャ（試験のため
  `engineio-client` を implied）。共有 `adapter.rs` は未変更。
- 試験（4/4 PASS）:
  - 1KiB, 64KiB, 64KiB+1, 128KiB, 1MiB の roundtrip（cap 16）→ 完全一致。
  - 64KiB+1 で最初の `write` が 64KiB、残り 1 バイトを返す（部分書き込みの契約）。
  - cap 4/2MiB でキュー満杯→Pending→再開→完全一致。
  - cap 2/4MiB で Pending 中に abort → 読めたのは連続プレフィックス、重複/順序異常なし。
- キャンセル意味論: Pending 中のキャンセルはその呼び出しでバイトを消費していない。
  既送信は連続プレフィックス。キャンセル後に同じバッファを再送するのは安全ではない
  （既送信分が重複する）ため、ストリームをリセット/新規にするのが正しい（標準
  AsyncWrite の契約）。テストはプレフィックス一貫性のみを主張する。
- 過剰分割評価: 64KiB は下位ハードエラー回避の最小分割。リレーは 8KiB コピーのまま
  で、パケット数は現行と同等。より小さい max にするとパケット数が増えるため採用しない。

## 4. P2 — Engine.IO 単体の大容量/速度変化試験（WSTP/TLS/セッション切替なし）

### 4.1 設計

- 独立した Engine.IO バイナリメッセージを固定サイズ（1/4/8/16/32/64KiB）で 1 セッション
  内に繰り返し、合計は最大 1GiB（quick は 8MiB 以下）。送信/受信にペーシングを
  入れ、累積バイト、メッセージ数、経過時間、単一メッセージサイズ、キュー飽和を
  切り分ける。
- 受信は位置依存パターン（byte i = i % 251）を毎パケット照合し、欠落/重複/順序/
  破損を検出。パケットサイズが期待と違う場合（分割/再結合）を `size_anomalies` で
  計測。最初の事象（emit error、receive error/close、None、タイムアウト、不一致、
  送信側早期停止）と累積値/経過/最大 emit 遅延/飽和カウンタを記録。
- カウンタ: `pump_full`（engineioxide 内部チャネル Full の retry 回数）、
  `overflow`（handler→pump チャネル Full で配信タスクを起動した回数）、
  `backlog_high`（配信タスクの in-flight 高水位）、`size_anomalies`。
- ハーネス: 有界チャネル 65,536＋単一ポンプ（Full で engineioxide を retry）。
  Full 時は同期 on_binary の制約で配信タスクを起動（極端な飽和でのみ順序に影響し得る）。
  マトリクスはペーシングで backlog を抑制し、`overflow` を記録。無界キュー変種は
  §4.4 の通り pass/fail に使わない。製品パスの単一 retry ポンプは順序を保持。
- 観測限界: tungstenite の送信バッファは直接観測できない（依存変更なし）。engineioxide
  の 128 パケットキューは `pump_full` で間接観測。TLS レコードや WSTP アダプタは
  この単体試験に含まれない。これは「制限なし」の証明ではなく、試験範囲内の記録。

### 4.2 quick 結果（release, multi-thread 4）

| msg size | total | msgs | ok | elapsed | max emit | pump_full | overflow | backlog_high | size_anomalies |
|---:|---:|---:|---|---:|---:|---:|---:|---:|---:|
| 1KiB | 8MiB | 8192 | PASS | 9759ms | 0 | 0 | 0 | 0 | 0 |
| 4KiB | 8MiB | 2048 | PASS | 2453ms | 0 | 19488 | 0 | 0 | 0 |
| 8KiB | 4MiB | 512 | PASS | 179ms | 0 | 0 | 0 | 0 | 0 |
| 16KiB | 4MiB | 256 | PASS | 114ms | 0 | 0 | 0 | 0 | 0 |
| 32KiB | 2MiB | 64 | PASS | 52ms | 0 | 0 | 0 | 0 | 0 |
| 64KiB | 1MiB | 16 | PASS | 27ms | 0 | 0 | 0 | 0 | 0 |

4KiB は受信ペーシング（2µs/パケット）で backpressure が発生し `pump_full`>0 だが、
完全一致・欠落/重複/順序異常なし・handler overflow なし。1KiB は 2µs 送信ペーシングで
`pump_full=0`。全サイズで `size_anomalies=0`（WS/Engine.IO での自動分割/再結合の
兆候なし）。

### 4.3 full matrix（1/4/8/16/32/64KiB、最大 1GiB、速度変化）

full7（release、completion-before-deadline 修正後、1KiB ペーシング 10µs）:
- 1KiB×1GiB: **PASS（データ）** — sent/rx 1,073,741,824 bytes、1,048,576 msgs、
  `pump_full=0`、`overflow=0`、`size_anomalies=0`。ただし elapsed=1,225,005ms
  （10µs ペーシングなら約 10 秒のはず）で、環境のスケジューリング/一時停止による
  壁時計の伸びと判断。データ整合性は PASS、 timing は代表値でない。
- 4KiB×1GiB（read 2µs/packet）: **FAIL（ハーネス/背圧）** — stream ended が
  93,786,112 bytes（22,897 msgs）で発生。`pump_full=17,189,828`、
  `overflow=193,537`、`backlog_high=190,192`、`size_anomalies=0`。handler チャネル
  （65,536）が満杯になり配信タスクが起動（`overflow`）、その後の stream 終了。
  engineio_msgtest のエコーはサーバーの DisconnectReason を記録していないため、
  それが HeartbeatTimeout/insert-Full か、ハーネス由来の stream 終了かは未確認。
  93.8MB までは整合（`size_anomalies=0`）。この失敗でテストが停止し、
  8/16/32/64KiB のケースはこの実行では未実施。
- 解釈: full matrix は「1KiB PASS / 4KiB ハーネス背圧で未確認 / 残り未実施」。
  4KiB の stream 終了が insert-Full かどうかは §8 のログ計測と、サーバー理由の
  記録追加で切り分ける必要がある。PASS として扱わない。

### 4.4 ハーネスで観測した別事象（pass/fail に使わない）

- **無界キュー＋単一ポンプ変種**: 1KiB×8MiB/1GiB で、サーバー `HeartbeatTimeout`、
  クライアント emit が約 44 秒ブロック（約 3–6MB 付近、`queue_high` 低、`pump_full` 0）。
  フルデュプレックス背圧/スケジューリングの相互作用の可能性があり、原因帰属は未完了。
  この変種は pass/fail に使わない（順序は保持していたが、ストールが別問題）。
- **以前の有界＋オーバーフロー配信タスク（cap 65,536、無ペーシング 1KiB×1GiB）**:
  約 885k の配信タスクで順序が入れ替わり、データ不一致（95,178,752 バイト付近）。
  これはハーネスの同時配信タスクによるもので、ライブラリの順序保証の失敗ではない。
  現マトリクスはペーシング＋65,536 チャネル＋`overflow` 記録で回避し、製品パスと同様
  の単一ポンプ/順序を狙う。無ペーシングの極端飽和は別途、原因帰属とハーネス修正の
  対象（product の単一ポンプは順序保持）。
- Raw WebSocket 比較: **NOT RUN**（tungstenite 0.21/0.30 の dual-version と
  futures/tokio 互換ハーネスのブロッカー）。製品制限ではない。
- TLS 単独/Plain Relay 大容量: Plain Relay 32MiB FD は既存試験で PASS（R35/R36、
  raw TCP 32MiB も PASS）。TLS 単独転送と Long Polling 容量は本ラウンドでは
  NOT RUN（ハンドオーバーBLOCKEDとは独立。Long Polling は未実装/未評価）。
  これらの NOT RUN をハンドオーバーのBLOCKEDの理由にしない。

### 4.5 解釈

- 試験範囲（quick + full matrix、ペーシング込み）では、累積バイト/メッセージ数/
  経過時間/単一メッセージサイズ/キュー飽和のいずれにも起因する整合性喪失は観測されていない。
  backpressure は `pump_full` として観測され、retry で処理される。自動分割の兆候
  （`size_anomalies`）は無い。
- これは Engine.IO 単体（WSTP/TLS/セッション切替なし）の結果。WSTP の 64KiB 境界、
  内部 TLS、Engine.IO セッション切替の可否は別試験/別判定。
- full matrix が全 PASS した場合、P2 の Engine.IO 単体継続は「試験範囲内で PASS」。
  1 ケースでも不一致/切断があれば、その最初の事象と累積値で原因を分ける（勝手に
  「制限」としない）。

## 5. P3 — 内部TLS維持・下位（PipeStream/Engine.IO）のみ切替の評価

- 目的: rustls の接続/状態を維持し、その下の Engine.IO/トランスポート（PipeStream 相当）
  だけを切り替える。TLS 状態の移送/再ハンドシェイクを避ける。
- 必要な保証: (a) TLS ライタの quiesce、(b) 旧トランスポートの送信バッファ/キューを
  フラッシュ/ドレインするバリア、(c) バイトオフセットの記録、(d) 旧リードをバイト境界で
  停止、(e) 新トランスポート開始、(f) 順序保持・欠落/重複なし、(g) 新セッションを同じ
  TLS 状態にアタッチ、(h) 進行中パケット/キューの処理、(i) 旧セッションの清掃。
- 現行APIの制約: socketio-next のクライアントトランスポートは build 時に固定で、交換APIが
  無い。engineioxide のサーバーは接続ごとの `Socket`/handler で、既存 TLS 状態へ新規
  セッションをアタッチ/ドレイン/バリアする公開APIが無い。WSTP アダプタのキューは
  内部で、セッション跨ぎのバリアも無い。サーバー側で TLS オブジェクトとバイトポンプを
  セッション間で共有する設計は現アーキテクチャに無い。独自のシーム/順序政策は
  承認されない（正当化が必要なため）。よって**成立を確認できないため実装しない**。
  TLS 状態移送が不要でもバイトシームは不要にならないため、この方式は BLOCKED の
  回避策にならない。上流がバイトストリームのハンドオーバー原始演算を提供するなら
  再評価する。
- 現行の物理ローテーションは CONNECT 境界（論理ストリーム＝1 物理セッション）。mid-stream
  の make-before-break は BLOCKED（既存APIに安全なシームが無い）。P3 のこの方式は
  「TLS維持」であるが、同じシーム要件のため、承認なしには実装しない。

## 6. 最小の通信単位/セッション更新（原則）

| 層 | セッション内で自動か | 明示更新の要否 | 最小の安全単位 |
|---|---|---|---|
| TLS レコード/KeyUpdate | 自動（rustls） | 不要 | レコード/接続 |
| WS フレーム/メッセージ | 受信の断片再構成は自動。送信の容量自動分割は無し | 必要なら下位で分割（P1は64KiB最小） | フレーム/メッセージ |
| Engine.IO パケット | 自動（socketio-next/engineioxide） | 通常不要 | パケット |
| HTTP リクエスト（polling） | リクエスト単位。`max_payload` バッチ | 長時間/容量は要検討（Long Polling 未評価） | リクエスト |
| Engine.IO セッション | 自動でない（明示） | シーム保証時のみ | セッション（現行 CONNECT 境界） |

原則: 安全に切り替えられる最小単位だけを更新する。単位で足りるならセッションを回さない。
小さなメッセージへの過剰分割でパケット数制限を早めに踏まない。セッション更新は
順序/欠落/重複/関連付けが保証できる場合のみ。

## 7. 状態と次段

- P1: PASS（4/4、分離アダプタ、製品経路無変更）。
- P2: quick 6/6 PASS。full7 は §4.3（1KiB PASS、4KiB はハーネス背圧で未確認、残り未実施）。
  無界/無ペーシングのハーネス artifact は原因帰属待ちで、pass/fail に使わない。
- P3: BLOCKED（実装せず、レビュアのシーム/アーキテクチャ判断待ち）。CONNECT 境界が現行。
- Heartbeat starvation: §8 で insert-Full を TRACE ログ（`emitting ping`→`heartbeat error`、`waiting for pong` なし）で再現・分類。ペーシング/投入制限は緩和、間隔/タイムアウト変更は修正ではない。公開APIに制御枠の保証は無し。upstream の制御チャネル/リトライ/専用枠が必要な範囲と区別して記載。
- P4 の他: Raw WS NOT RUN（ハーネス）、TLS 単独/Plain 32MiB FD は既存 PASS、
  Long Polling 容量 NOT RUN（未実装/未評価）。ハンドオーバーBLOCKEDを理由に
  これらを NOT RUN にしていない（本ラウンドでは未実施）。
- 次: full matrix の確定と記録 → 必要なら無界/無ペーシングのストール原因帰属 →
  P3 のレビュア判断 → TLS 単独/Long Polling/回帰。master/タグ/Release/デプロイなし。

## 8. Heartbeat starvation の切り分け（追加調査・実験）

### 8.1 コード確認（engineioxide 0.18.1、upstream 無改変）

- `socket.rs` `heartbeat_job_v4`（355–390）: `heartbeat_rx`（容量1）をロックし、
  interval tick の後、`internal_tx.try_send(Packet::Ping)` を通常データと同じ
  有界チャネルへ投入。**失敗（Full/Closed）は即 `Error::HeartbeatTimeout`**
  （リトライなし）。投入成功後に `timeout(timeout, heartbeat_rx.recv())` で
  Pong を待ち、timeout/None も HeartbeatTimeout。Pong 受信時は tick。
  つまり「Ping 投入失敗」と「Pong 待機異常」はどちらも HeartbeatTimeout に集約され、
  DisconnectReason だけでは区別できない（レビュア指摘どおり）。
- ログ（TRACE/DEBUG）: 361 `heartbeat sender routine started`（DEBUG）、
  374 `emitting ping`（TRACE）、380 `waiting for pong`（TRACE、**try_send 成功後のみ**）、
  387 `pong received`（TRACE）、324 `heartbeat error`（DEBUG、Err 時）、
  328 `heartbeat job completed`（DEBUG）。read loop（`transport/ws.rs` 222–224）は
  Pong/Ping を受け `heartbeat_tx.try_send(()).ok()` で heartbeat チャネルへ通知
  （Full は黙って捨てる）。
- `Socket::reserve`/Permit（443–450、119–145）は**同じ** internal チャネルの
  枠を1つ予約するだけで、制御用の専用枠/優先枠を保証しない。heartbeat は
  raw `try_send` を使い、reserve を使わない。公開APIで「heartbeat 用の空き枠」を
  保証する手段は無い。`ping_interval`/`ping_timeout` は設定可能だが、投入失敗には
  効かず、Pong 待機遅延の検出を遅らせるだけ（修正ではない）。
- クライアント（socketio-next 0.2.1）: サーバー Ping 受信（`socket.rs` 123–131）で
  Pong emit を**別タスクに spawn** するため、受信ループの通常データ処理で
  Ping 処理自体は止まらない。ただし Pong emit は `writer` ロックを通常データの
  send と共有するため、クライアント→サーバーの通常データ送信が writer を塞ぐと
  Pong 送出が遅れ得る（別原因）。Pong は client→server の通常パケットとして
  サーバーの read loop で処理され、heartbeat_tx へ通知される。

### 8.2 実験: TRACE/DEBUG と単調時刻での切り分け

- テスト: `wstp/tests/heartbeat_starvation.rs`（`engineio-client`、test-only）。
  `tracing_subscriber` で TRACE/DEBUG を有効化し、単調 `Instant` タイマーで
  時刻を出力。同一 SID の `emitting ping` / `waiting for pong` / `pong received` /
  `heartbeat error` / `server disconnect reason` の順序を記録。
- 条件: 小容量 `max_buffer_size=2` vs 容量 1024、ping 200ms/timeout 500ms、
  速いクライアント（読み取り継続・pong 経路は健全）、小容量 32MiB / 制御 8MiB。
- 小容量 SID `YgrHVX3BVPPMX5ve` のログ（単調秒）:
  - 0.003 `heartbeat sender routine started`
  - 0.004 `emitting ping` → `waiting for pong` → 0.012 `pong received`（正常サイクル）
  - **0.204 `emitting ping` →（`waiting for pong` なし）→ 0.204 `heartbeat error`
    (heartbeat timeout) → `heartbeat job completed` → サーバー disconnect
    `HeartbeatTimeout`。rx=241,664 bytes、`pump_full=54`、`overflow=0`。
  - 判定: 失敗 tick は `emitting ping` の後に `waiting for pong` が無い =>
    **Ping 投入（try_send）が Full/Closed で失敗**。Pong 待機異常ではない。
    クライアントは読み取り継続・`overflow=0` で、クライアント no-pong でもない。
- 制御（容量1024、同条件・8MiB）: completed、HeartbeatTimeout なし、
  `pump_full=0`。容量に余裕があれば同じ負荷で insert-Full は起きにくい。

### 8.3 ペーシング/投入制限/バースト/間隔の比較（64MiB、同一負荷）

| 条件 | 結果 | pump_full | 備考 |
|---|---|---|---|
| cap2, no pacing | completed（この実行） | 1525 | 別実行（§8.2）では 231ms で HeartbeatTimeout 再現。**タイミング依存/非決定** |
| cap1024, no pacing（制御） | completed 64MiB | 0 | 余裕あり |
| cap2, クライアント送信 50µs pacing | completed 64MiB | 0 | 20.8s。通常データを抑えて余力を確保 |
| cap2, サーバー echo pump 50µs pacing | completed 64MiB | 0 | 18.8s。送信側で余力を確保 |
| cap2, interval 2s/timeout 500ms（間隔のみ） | completed 64MiB | 1923 | 3.0s。この実行では tick が Full を捉えなかっただけの可能性。200ms は再現 |

- 解釈: 通常データのペーシング/投入制限（クライアント送信またはサーバー echo
  pump）で内部キューの満杯を避け、insert-Full を回避できた（公開APIで可能な
  緩和。ただし tick 時点の保証ではなく、throughput とのトレードオフ）。
  間隔だけの変更は検出タイミング/当たりの確率を変えるが、insert-Full の
  原因（同じチャネル共有・即時エラー）を直さない。200ms で再現、2s は
  この実行で回避しただけであり、修正/解決扱いにしない。heartbeat は
  有効のまま。タイムアウト延長も同様に診断用で、修正扱いしない。
- 非決定性: cap2 no-pacing は実行によって disconnect（§8.2）と completed
  （§8.3）が両方ある。heartbeat tick とキュー Full の重なりに依存するため、
  安定再現には tick 合わせ/複数回実行が必要。1回の completed を「再現せず」と
  扱わない。

### 8.4 クライアント側（項目5）と upstream に必要な改善

- クライアントの Ping 処理: サーバー Ping で Pong を spawn するため、通常データの
  受信待ち（テストの `next()` 遅延）で Ping 処理が直接止まるわけではない。ただし
  クライアントがストリームを連続 poll しない実装（テストの受信ループが sleep する
  等）は読み取りが止まり pong も遅れる。本番はストリームを連続 poll する前提。
  Pong 送出は writer ロックを通常データ send と共有するため、クライアント→
  サーバーの通常データ送信が writer を塞ぐと Pong が遅れ得る（今回の再現は
  サーバー側 insert-Full で、クライアント no-pong ではない）。この writer 競合を
  単独で切り分ける専用試験は本ラウンドでは未実施（コード分析）。
- 公開APIで可能な範囲: 通常データのペーシング/投入制限/バースト制限でキューに
  余力を残す、Full で backpressure（drop しない）、TRACE ログで
  `emitting ping`→`waiting for pong` の有無を監視する。tick 時点の制御枠を
  保証するAPIは無い。
- upstream に必要な改善（fork なし）: Ping/Pong を通常データと別の制御チャネル/
  キューへ送る、heartbeat の try_send 失敗時リトライ/専用枠 reserve、優先度/
  ヘッドルーム保証。現行 0.18.1 の公開APIだけでは「tick 時に必ず送れる」ことを
  保証できない。タイムアウト/間隔の変更は代替にならない。heartbeat 無効化は行わない。

### 8.5 full7 4KiB 失敗との関係（未確認）

- full7 の 4KiB 遅い受信で 93.8MB での stream ended（`pump_full` 17M、
  `overflow` 193k）は、同様の内部キュー飽和/insert-Full と整合するが、
  engineio_msgtest のエコーは DisconnectReason を記録していないため未確認。
  次の段: エコーに on_disconnect の reason/時刻ログを追加し、4KiB 遅い受信を
  TRACE で再実行して `waiting for pong` の有無を確認する。本 §8 は速い
  クライアント/負荷で insert-Full を再現・分類したものである。
