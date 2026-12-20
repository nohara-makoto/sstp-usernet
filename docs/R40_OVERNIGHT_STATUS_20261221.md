# R40 夜間自律作業 — ステータス（2026-12-21）

R39 の指示を維持し、R40（P0–P13）のうち実施可能な開発・修正・検証を継続した
結果。作業ブランチ `feature/unified-client` に commit/push（master マージ・タグ・
Release・GHCR 公開・本番デプロイは禁止／未実施）。正式リリース操作は行わない。

## 0. 判定サマリ（v0.2.0-rc1）
- Credit Relay（relay_credit）: **GO** — 非対称 Window の full-duplex 往復
  ハングを修正し、全 10 組合せ＋極端非対称 32/64MiB、R33 cargo suite、early-FIN、
  idle 閉包、transient stop/resume が PASS。
- non-credit Relay 大容量 upload/full-duplex（20MiB 級）: **NO-GO（未解決）** —
  engineioxide 0.18.1 の同期 `on_binary`（受信バックプレッシャ API 無し）が
  根本制約。P1/P2 findings どおり upstream async-ingestion か承認済み設計変更が
  必要。**本 R40 で新たに悪化したものではない**（元 fixture でも 20MiB で
  ConnectionReset/失敗することを確認＝既存の P1/P2）。
- P0（queue-capacity 未反映）: **FIXED + 検証済み**（実効容量 == 指定値）。
- P4（crate::credit ビルド + 接続準備の有限 Timeout）: **FIXED**。
- P5（試験ハーネス）: **FIXED**（strict fd_async2 + 自己試験、idle_probe の
  EOF/RST/Timeout/other 区別、timeout を成功扱いしない）。

## 1. P0 — queue-capacity のサーバー側未反映（修正・検証済み）
- 修正（2b8ae2d, 既存）: 非 users の `serve --mode relay/relay-credit` が
  `WstpHandler::new(on_stream).with_limits(queue_capacity_arg(args), ...)`
  （cli.rs:572-575）を適用。users 経路（cli.rs:444-445）と整合。production
  default は 256 のまま。重複変更なし。
- 検証（`wstp/tests/p0_queue_capacity.sh`、wstp-diagnostics ビルドで実効容量を
  取得）:
  - relay / relay-credit サーバー: 指定 64/256/1024/4096 → 実効 == 指定（PASS 8/8）。
  - 既定（フラグ無し）→ 256（PASS）。
  - 範囲外 0/5000/non-numeric → 非ゼロ終了で拒否（PASS）。
  - relay-credit full 32MiB @ サーバー qcap 4096 で完全性 PASS。
- 再評価: 「qcap 非依存」判断はサーバー側未反映が原因の一部だった。修正後は
  実効容量が指定どおり。ただし non-credit 大容量 upload/full-duplex の
  根本制約（P1/P2）は別途残る（§5）。R37/R38 の qcap 非依存の結論は
  サーバー側未反映を踏まえて再評価を要するが、非 credit の真のバックプレッシャ
  は依然 NO-GO（engineioxide 同期 API）。

## 2. P2 — Credit Relay 非対称 Window の根本修正（FIXED）
- 原因: `credit_inner` の rw 書き込みが select 前にブロッキング（`rw.write_all`
  相当）→ full-duplex で循環待ち。一方、非ブロッキング pump は slow-receiver を
  回帰。grants 位置（before/after select）も early-FIN 遷移に影響。
- 修正（d660e08）: rw drain を **select のブランチ**に（offset 保持の
  `rw_inflight`、idle 時は pending で決して誤発火せず）。grant を select の
  後（当期コミットを反映、ラグ無し）。credit EOF 時に `buf_in` を raw へ
  flush してから fail-closed（`flush_buf_in_to_raw`、rw_inflight 尊重・
  timeout 付き）で、EOF で未フラッシュのフレームを落とす budget flake を解消。
- 証拠（修正前 FAIL → 修正後 PASS）:
  - R38 の 64KiB/2MiB HANG → 修正後 32MiB full-duplex PASS（全 10 組合せ）。
  - 極端非対称 64KiB/2MiB・2MiB/64KiB 64MiB full-duplex PASS。
  - R33 cargo suite（fix_regression incl. fullduplex_early_fin、negatives incl.
    budget、recovery、maxtotal、coexistence、fullduplex_iso）全 PASS。
  - `fullduplex_early_fin` 6/6、`negatives` 5/5×6、p3_timeout（continuous + idle 閉包）PASS。
  - slow-receiver 20/32/64MiB PASS、128MiB full 非対称 PASS、transient pause PASS。
- R33 キャンセル安全性・Credit accounting・順序・有限メモリは維持（cargo suite
  で確認）。プロトコル変更なし。

## 3. P4 — crate::credit ビルドエラー + 接続準備の有限 Timeout（FIXED）
- `cli.rs`: `credit_max_total` を所有値に hoist し、spawn へ 'static を渡す
  （E0521 borrowed-data-escapes を解消）。
- `Cargo.toml`: `credits`/`relay-credits` が `engineio-client` を imply
  （wstp-e0 は cli.rs で engine_client を参照するため単独ビルドに必要）。
  既定ビルドは不変（両 feature とも default-off）。engineio-client を含む
  全組み合わせがビルド成功（`credits` 単独/relay-credits 単独も可）。
- 接続準備の有限 Timeout（データ経路は進捗ベースのまま、絶対終了しない）:
  - `relay_credit::exchange_prelude`/`read_prelude` を setup 限定 Timeout で
    囲む（prelude 無しの無限待機を解消）。
  - credit クライアントの `read_opcode`/`read_connect_rest` を `connect_timeout` で
    囲む。
  - `server.rs` の `read_connect_rest`（CONNECT 解析）を setup Timeout で囲む
    （既存の opcode 10s と整合）。
- 継続通信は absolute timeout で終了しない（credit_inner は
  last_progress+idle の進捗ベース）。`crate::credit` ビルドエラー解消。

## 4. P5 — 試験ハーネス修正（FIXED）
- `fd_async2.py`: 位置依存 xorshift パターン（固定 16B 繰り返しでない）、
  streaming sha256（メモリ一定）で download/full を**厳密**に
  長さ==size かつ 内容一致（末尾追加/重複/欠損/順序逆転/位置破損を検出）。
  `--selftest` で異常（欠損/重複/順序/末尾/位置/接続拒否）を正しく FAIL 判定
  することを確認（PASS）。upload は同一パターンを harness の sink sha へ。
- `sender.py`: download target が fd_async2 と同じ位置依存パターンを送るよう
  修正（strict 検証と整合）。
- `p1_regressions.sh`: upload 期待 sha を位置依存パターンから算出。
- `idle_probe.py`: SOCKS5 client-first グリーティング順のバグ修正（送信後に
  応答読込）。recv-only を poll（send-B の交絡回避）し FIN/RST/Timeout/other を
  区別。**read Timeout を closed-success としない**（TIMEOUT_NOT_CLOSED exit 2）。
  p3_timeout 用の最終行契約（CLOSED/SURVIVED）は維持。検証: relay-credit の
  idle 閉包は FIN で CLOSED（pass）、非クローズ mock は TIMEOUT_NOT_CLOSED
  exit 2（誤パスしない）。
- 注意: non-credit upload/full-duplex 20MiB は **既存の P1/P2**（元 fixture +
  現行バイナリでも ConnectionReset/失敗を確認）で、本ハーネス修正による
  リグレッションではない。strict 化で credit は全 PASS、non-credit download/
  full は PASS、non-credit upload 20MiB のみ既存 P1/P2 で失敗（正しく検出）。

## 5. P13 — Git 管理
- 重要試験プログラム（idle_diag/idle_compare/mock_front、qcap_sweep、up_test、
  p3_matrix/p3_ud2/p3_slow_fd/p3_pause）を `wstp/tests/` にコピーし git 管理。
- 主要ゲート（p0/p1/p3_timeout/p5_credit_matrix/p32_*）は既に repo 内。
- 秘密・実 payload・本番バイナリはコミットしない（診断は test-only feature）。

## 6. P1/P2 non-credit 大容量 — 依然 NO-GO（既存・未解決）
- 原因: engineioxide 0.18.1 は同期 `on_binary`（ハンドラ内 try_send/close）で、
  受信側バックプレッシャを表現する公開 API が無い（inbound read throttling 不能、
  fork 禁止）。非 credit の大容量 upload/full-duplex は ~3MiB 付近で
  truncate/reset。キュー拡大だけでは不可（message-count チャネル、slow-receiver
  64MiB は qcap4096 でも ~2.5MB）。非 credit の large は P1/P2 findings の
  upstream async-ingestion か承認済み設計変更が前提。
- 本 R40 で non-credit が新規に悪化した証拠はない（元 fixture でも 20MiB 失敗）。

## 7. P7/P8 — 耐久・並列（clean 結果とスクリプトバグの切り分け）
- clean credit full 32MiB full-duplex: **PASS**（ok=True, 32MiB, 38s、debug/alt ports）。
- P8 並列 credit: **16/16 OK**（16MiB full-duplex ×16、セッション独立・資源回収OK）。
- 注意: 初期の `dur_credit.sh` は FAIL を出したが、原因は**スクリプト**（front
  restart の readiness 未確認・即時 rc=1/diag ビルド・ポート残留）でありサーバー
  回帰ではない（clean full 32MiB PASS と P8 16/16 で裏付け）。clean な
  `dur_clean.sh`（robust restart + readiness、~20min）を背景実行中。
- non-credit 大容量は P1/P2 NO-GO（§6）のため耐久の対象外（小容量のみ）。

## 8. 承認待ち／禁止（未実施）
- master マージ、正式タグ、GitHub Release、GHCR 公開、本番デプロイ/本番変更、
  ホストネットワーク/Firewall/DNS 変更、セキュリティ境界/認証/TLS 検証の緩和、
  Engine.IO フォーク、無制限キュー、新規 unsafe、production default 256 の変更、
  WSTP 実験の既定有効化、プロトコル非互換変更、未実施試験の PASS 扱い。
- P1 non-credit の設計変更（upstream async-ingestion 採用等）は承認事項。