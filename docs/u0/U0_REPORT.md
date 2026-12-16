# U-NET U0 実行結果（2026-12-17）

- 正本: `docs/UNIFIED_USERNET_PLAN.md` Draft 2.0 / `docs/UNIFIED_USERNET_U0_FEASIBILITY.md`
- 基準: `integration/sstp-wstp @ 9c3c4a1`、U0設計 `eb53834` 以降
- 日付: 2026-12-17
- 状態: U0 実行（隔離PoC）。製品コード/既存仕様の変更なし。凍結Soakは不変（実行中）。プロトコル変更は比較/評価/提案のみ、採用は責任者レビュー後。製品統合はU0レビュー後。
- 記録: `docs/u0/evidence/`（ログ/SHA）、`docs/u0/harnesses/`（PoCソース、製品コードではない）、本レポート。

## 1. 結果サマリ

| PoC | 結果 | 概要 | 証跡 |
|---|---|---|---|
| PoC-1 受動TCP accept（netstack/TUN） | **PASS** | netstack-smoltcp 0.2.5 の `TcpListener` で TUN 経由の着信 TCP を受理し、エコー内容一致（`ping-poc1`） | `evidence/poc1.log`, `poc1_client.log`, `poc1_binary.sha256` |
| PoC-2 WSTP 能動外向き / 受動着信 | 能動 **PASS** / 受動 **NOT_RUN/BLOCKED** | クライアント SOCKS5 → サーバー relay → ローカル HTTP の能動外向きは `poc2-hello` で一致。サーバー起点のクライアント向け新規接続は現行 L4/CLI に経路なし | `evidence/poc2.log` |
| PoC-3 Linux TUN ↔ 受理接続ブリッジ | **BLOCKED/NOT RUN** | PoC-1 で受動 accept/TUN 輸送は実証。ただし受理 TCP/UDP ストリームと TUN IP パケットの変換（MRU/MTU/half-close/回収、能動方向）は実装/検証未了。設計/プロトタイプが必要 | `U0_FEASIBILITY.md` §4/§7、レビュー事項 |
| PoC-4 共通 IP 論理ハーネス | **PASS** | 固定/動的、受動/能動分離、重複拒否、世代/再利用/旧フロー拒否、broker 予約、失効/新規セッションなど 14/14 PASS（論理ハーネス、製品実装ではない） | `evidence/poc4.log`, `harnesses/poc4/common_ip_harness.py` |
| PoC-5 VXLAN 固定戻り → WSTP TUN | **BLOCKED/NOT RUN** | VXLAN 対向/underlay/WSTP TUN 端末/戻り経路の隔離環境・実装が未整備。既存 VXLAN はサーバー側固定 VTEP/VNI で、WSTP TUN 着信は未実装 | レビュー事項/未解決 |

U0 総合: 成立性調査は完了。受動スタック accept（PoC-1）、能動外向き（PoC-2 active）、共通 IP 論理（PoC-4）は成立見込み/実証。WSTP TUN の受動着信のエンドツーエンド、TUN ブリッジ、VXLAN 双方向は BLOCKED/NOT RUN で、要件は削除しない。U1（Gateway/発信）は継続可能、U3/U4 は本レビュー/プロトタイプ後に判断。

## 2. PoC 詳細（受動/能動の区別を含む）

### PoC-1: 受動 TCP accept（PASS）
- 構成: `tun-rs` 2.8.21（TUN 10.10.10.2/24, offload）+ netstack-smoltcp 0.2.5（enable_tcp/udp/icmp, MTU 1500）。クライアントは 10.10.10.9/32（lo に付与）から 10.10.10.1:8080 へ接続し `ping-poc1` を送信。ハーネスは `TcpListener` を受動 accept し、読み書きをエコー。
- 結果: ハーネス `PASS1 local=10.10.10.9:36695 remote=10.10.10.1:8080` / `ECHO_DONE`、クライアント `CLIENT_ECHO b'ping-poc1'` / `CLIENT_OK`。**受動（listener/accept）**の成立。能動（connect/initiate）は本 PoC の対象外で、PoC-2 の能動外向きで別途確認。
- 環境/証跡: `unshare -Urn`（user+network namespace）で隔離、専用 workdir/target、`CARGO_BUILD_JOBS=2`。rootless Podman の `podman run` はハング（SIGTERM/timeout）、sudo なしのため userns/netns を使用。PoC-1 バイナリ SHA は `evidence/poc1_binary.sha256`。ログは `evidence/poc1.log`/`poc1_client.log`。
- 注意: ログの `local`/`remote` は netstack の `TcpStream` アドレス表記に依存（クライアント/サーバーの表記が入れ替わって見える）。受理/エコー/content は成立。アドレス規約は U1 で確認対象。

### PoC-2: WSTP 能動外向き（PASS）/ 受動着信（NOT_RUN/BLOCKED）
- 能動外向き: `wstp-e0 serve --mode relay`（127.0.0.1:19081, ws, users.toml）と `wstp-client socks5`（127.0.0.1:11080 → `http://127.0.0.1:19081`, key alice, peer-spki server）を起動し、クライアント SOCKS5 経由でローカル HTTP（127.0.0.1:19090）を取得。`curl` 体 `poc2-hello` で一致（`POC2_ACTIVE_PASS`）。WSTP バイナリ SHA: `wstp-e0 7616030d…`, `wstp-client 8da1cb7c…`。
- 受動着信（サーバー→クライアント）: 現行の `wstp-e0`/`wstp-client` のサブコマンド/CLI はクライアント起点の proxy/relay（SOCKS5/HTTP CONNECT/connect）で、サーバーからクライアントへ新規接続を起点付けるリスナー/制御パスは公開されていない。`serve --help` の operator-local 呼び出しのパニックは本試験の製品不具合ではない（サブコマンド一覧は genkey/serve/connect/socks5）。よって受動着信は **NOT_RUN/BLOCKED**。プロトコル/トランスポート拡張（逆方向制御/リスナー、クライアント側 accept ブリッジ、IP パケット搬送）は比較/評価/提案に留め、採用は責任者レビュー後。任意 IP 搬送の自動承認なし。
- 証跡: `evidence/poc2.log`（能動 fetch、バイナリ SHA、サブコマンド、受動の NOT_RUN/BLOCKED 注記）。

### PoC-3: TUN ↔ 受理接続ブリッジ（BLOCKED/NOT RUN）
- PoC-1 は TUN ↔ netstack の受動 accept/エコーを実証。PoC-3 が対象とする「受理した TCP/UDP ストリームを TUN の IP パケットへ変換（および逆方向）」「MRU/MTU、half-close、バックプレッシャ、回収」「クライアント側特権/オペレータ管理経路」「能動方向」は、実装/検証未了。TUN は IP パケット、WSTP 着信は L4 ストリームという変換セマンティクスの設計/プロトタイプが先に必要。製品コード/仕様は変更していない。BLOCKED として設計/プロトタイプを U0 レビュー/次作業に付す。

### PoC-4: 共通 IP 論理（PASS）
- `harnesses/poc4/common_ip_harness.py`（論理ハーネス）で、固定/動的、受動/能動の追跡分離、重複配備拒否、teardown 後の旧世代拒否、IP 再利用時の新世代/旧フロー拒否、broker 予約、失効/許可変更後の新規セッション、受動/能動の独立性を試験。14/14 PASS。`evidence/poc4.log`。論理ハーネスであり製品実装ではない。実装時は Router/IpAllocator/SessionRegistry の既存責務に統合し、U0-W4/U3/U4 で実トラフィック/回収を確認。

### PoC-5: VXLAN 双方向（BLOCKED/NOT RUN）
- 既存 VXLAN はサーバー側の固定 VTEP/VNI、UdpSocket、内 Ethernet/IPv4、ingress_allow 既定空、既定拒否、管理者戻りルート（AGENTS §15.3）。WSTP TUN 端末への戻り/送信元保持/着信は未実装。隔離環境に VXLAN 対向/underlay/WSTP TUN 端末/戻り経路を用意できず、PoC-5 は **BLOCKED/NOT RUN**。不足点: VXLAN 対向/保護 underlay、WSTP TUN 受動着信（PoC-2/3 の結果に依存）、戻りルート/送信元/ACL の統合、隔離対向。VXLAN 発信（能動）は別途 U2/U4 で扱える。

## 3. 成立性の結論と未解決事項

- 成立見込み/実証: スタックの受動 TCP accept（netstack-smoltcp 0.2.5 + TUN）、WSTP の能動外向き（クライアント SOCKS5 → server relay → 宛先）、共通 IP の論理ルール（重複/世代/再利用/旧フロー/ broker/失効）。
- 未解決/BLOCKED: WSTP トランスポート越しの受動（サーバー起点）配送の方式、クライアント TUN のストリーム↔IP パケット ブリッジ（能動含む）、共通 IP の実装/所有権/世代の実トラフィック、VXLAN の WSTP TUN 戻り/ingress/送信元、資源/同時着信/キューの初期値。
- 環境: rootless Podman の `podman run` がハング（SIGTERM/timeout）、sudo なし、リモートは RAM 952Mi でビルド不適。U0 は `unshare -Urn` + 専用 workdir/target + job 制限で実施。Soak の worktree/バイナリ/Cargo.lock/プロセス/証跡は不変（01:06 JST 時点 130589/13058、失敗0、RSS 8056 kB、FD 11、threads 9）。別ホスト/専用環境の承認があれば PoC-3/5 を再実行可能。
- 責任者レビュー事項: 受動配送の許容方式（L4 拡張/クライアント accept ブリッジ/IP パケット搬送）、TUN ブリッジのセマンティクス、共通 IP の範囲/実装、VXLAN ingress/戻りと WSTP TUN のマッピング、資源上限、PoC-3/5 の再実行環境/承認。要件の削除/緩和はしない。

## 4. 採用推奨方式（レビュー用・未採用）

1. 受動着信: 既存 L4 の逆方向/リスナー拡張、クライアント側 accept ブリッジ、IP パケット搬送を比較。最小の L4 互換/セキュリティ影響の小さい方式を第一候補に評価し、プロトコル/仕様/セキュリティレビュー後に採用判断。IP パケット搬送は自動承認しない。
2. 共通 IP: 既存 Router/IpAllocator/SessionRegistry/Gateway/ACL を再利用し、認証主体/生存予約/世代/再利用/切断分離の共通アロケータを実装。PoC-4 の 14 項目を回帰/受け入れの基準に。
3. TUN ブリッジ: Linux クライアント限定の任意機能。受理ストリームと TUN IP パケットの変換（またはトランスポート接続と TUN スタックの直接統合）を設計/プロトタイプし、MRU/MTU/half-close/回収/クライアント側特権/オペレータ管理経路を検証。fail closed。
4. VXLAN: 固定 VTEP/VNI/経路/MAC/ACL/戻りルートを維持し、WSTP TUN 端末の戻り/送信元/ingress を統合。隔離対向で PoC-5 を再実行。
5. 進め方: U1（Gateway/発信）と U2 の能動/VXLAN 発信は継続。U3/U4（TUN/VXLAN 双方向）は本推奨方式の採用レビューとプロトタイプ後にゲート。U0 の BLOCKED/NOT RUN は要件削除ではない。

## 5. 試験証跡/再現

- `evidence/poc1.log`, `poc1_client.log`, `poc1_binary.sha256`, `poc2.log`, `poc4.log`, `SHA256SUMS`。
- `harnesses/poc1/`（Cargo.toml, src/main.rs, client.py）と `harnesses/poc4/common_ip_harness.py`（隔離PoC、製品コードではない）。
- 再現: PoC-1 は `unshare -Urn` 内で TUN 10.10.10.2/24、クライアント 10.10.10.9→10.10.10.1:8080、echo 確認。PoC-2 は WSTP バイナリと users.toml/HTTP サーバーで能動 fetch。PoC-4 は Python ハーネス。詳細コマンド/環境は上記と各ログ。
- 秘密: PoC の WSTP 鍵/ユーザーは PoC 用のダミー/テスト生成物。本番秘密/Soak 証跡は含まない。Soak 証跡は不変。

## 6. Soak/制約/レビュー要求

- 凍結 Soak（worktree 07bfb0d、バイナリ af7083ba…、Cargo.lock、実行/証跡）は変更しない。24h Soak は実行中（2026-12-17 01:06 JST 時点 130589/13058、失敗0、RSS 8056 kB、FD 11、threads 9）。完了/集計まで対象を変えない（最終収集 19:35 JST の自動化）。
- 製品コード/既存仕様/CI の変更なし。master 統合/タグ/正式リリース/本番配備は別承認。unsafe/upstream 無断改変なし。プロトコル変更は提案のみ。
- レビュー要求: 本推奨方式（受動配送/TUN ブリッジ/共通 IP/VXLAN）と BLOCKED/NOT RUN の扱いについて、責任者レビュー/採用判断を願う。U0 レビュー後に製品統合/次フェーズへ。U0 の完了は「調査+書面レポート」であり、着信/VXLAN 双方向の成立を主張するものではない。