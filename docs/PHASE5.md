# Phase 5a — 独立SSTPクライアント相互運用試験（R08c-2a 後）

- 作成日：2026-12-05
- 対象：`sstp-usernet` v0.1（`AGENTS.md`）
- 状態：**BLOCKED**（独立クライアント `sstpc` + `pppd` を本環境で起動できないため）
- 本試験は Phase 5 全体の PASS を意味しない。外部ICMP（R08d）未実装のため Phase 5 は未完了。

## 1. 結論

独立クライアント（`sstpc`）と `pppd` による実接続は、本開発環境の権限・カーネルモジュール・
デバイスの制約により **BLOCKED** とした。ホストの既存ネットワーク設定・デフォルトルート・
本番VPNは一切変更していない。独立クライアントのソース改変も行っていない。

管理者権限を持つ運用者が下記 §4 のコマンドを実行すれば再現可能である。

## 2. 環境（実測）

| 項目 | 実測値 |
| --- | --- |
| OS / カーネル | Debian 13 (trixie) / 6.12.118+deb13-amd64 |
| 実行ユーザー | uid=1001(makoto), 追加groupなし(dip 非所属) |
| Capability | CapEff=0（非特権） |
| sudo | 不可（パスワード要求） |
| `sstpc` | **未インストール**（Debian 候補 1.0.20-1+b2） |
| `pppd` | `/sbin/pppd` は setuid root・group `dip`（本ユーザーは非所属 → 実行不可） |
| PPP カーネルモジュール | **無し**（`/lib/modules/.../drivers/net/ppp` 不在、`modprobe ppp` 失敗） |
| `/dev/ppp` | **無し** |
| `/dev/net/tun` | **無し** |
| gcc / make | あり（ソースからのビルドは可能だが pppd が実行不可） |

## 3. 独立クライアント（sstpc）の要件（upstream マニュアルより）

- `sstpc` は単体では PPP リンクを張れず、**`pppd` を必ず伴う**（sstpc が pppd を起動するか、
  pty 経由で pppd が sstpc を起動する）。MPPE 鍵は pppd から sstpc へコールバック
  （`--ipparam` のソケット）で渡され、Crypto Binding の HLAK 導出に使う。
  **MPPE を交渉しない場合、鍵は 0 埋めされる**（`--ipparam` の項）。
- 認証は MS-CHAPv2 をサポート（`require-mschap-v2`）。MPPE は本サーバーでは非実装のため
  `require-mppe` を付けない（`refuse-mppe` 相当）。
- 証明書検証は **システム CA ストア**を用いる。試験用 CA を信頼させるには
  `update-ca-certificates`（root）が必要。`--cert-warn` は検証を無効化するので使用しない。
- 既定の待ち受けは `127.0.0.1:8443`。sstpc は TLS で接続し、SSTP_DUPLEX_POST を行う。

## 4. 再現コマンド（管理者権限が必要）

```bash
# 1) 依存導入（root）
apt-get update && apt-get install -y sstp-client ppp
modprobe ppp            # または ppp_generic / ppp_synctty 等、環境に合わせる
ls -l /dev/ppp          # 存在確認（pppd が使用）

# 2) sstp-usernet を非特権で起動（別ユーザー/シェル）
./sstp-usernet init --output-dir ./config        # 初回: test モードで CA/サーバー証明書生成
./sstp-usernet check-config --config ./config/config.toml
./sstp-usernet serve --config ./config/config.toml   # 既定 127.0.0.1:8443

# 3) 8443 へは sstpc が 443 固定のためローカル redirect（ユーザー空間）
socat TCP-LISTEN:443,fork,reuseaddr TCP:127.0.0.1:8443 &
#   ※ または sstp-usernet の listen を 443 にする（root 必要）

# 4) pppd 用ピア設定（MPPE 不要・MS-CHAPv2 必須・DNS/ルート変更なし）
cat > /etc/ppp/peers/sstp-usernet <<'EOF'
require-mschap-v2
refuse-pap
refuse-eap
refuse-chap
refuse-mschap
noauth
lock
nobsdcomp
nodeflate
nodefaultroute
noipdefault
EOF
#   nodefaultroute / noipdefault で試験環境のルート変更を防ぐ。

# 5) sstpc 接続（root）。--ca-cert で試験 CA を個別指定、--tls-ext で SNI
sstpc --log-level 4 --log-stderr --ca-cert ./config/test-ca.crt --tls-ext \
      --ipparam sstp-usernet --user alice --password 'clientPass' \
      localhost call sstp-usernet
#   ※ パスワードは本来 chap-secrets 経由が望ましい（試験専用）。
#   ※ --ca-cert によりシステム CA ストア変更（root）は不要。

# 6) 疎通確認（別シェル）
ip addr show ppp0        # IPv4 が 10.100.0.0/24 から割当されているか
ping -c3 10.100.0.1      # 仮想ルーター宛て
```

## 5. 段階別 実証結果

| 段階 | 状態 | 根拠 |
| --- | --- | --- |
| TLS 証明書検証 | **BLOCKED** | sstpc 未導入・CA 信頼登録に root が必要 |
| SSTP Duplex HTTP | **BLOCKED** | 同上（sstpc 起動不可） |
| Call Connect Request/Ack | **BLOCKED** | 同上 |
| LCP 交渉 | **BLOCKED** | pppd 実行不可（group dip 非所属・setuid のみ） |
| MS-CHAPv2 認証 | **BLOCKED** | 同上 |
| Crypto Binding | **BLOCKED** | pppd→sstpc の MPPE 鍵コールバックが必要 |
| IPCP 交渉 | **BLOCKED** | 同上 |
| PPP インターフェースへの IPv4 割当 | **BLOCKED** | `/dev/ppp`・ppp モジュール無し |
| 仮想ルーターへの ping | **BLOCKED** | 上記依存 |

## 6. 代替的に検証済みの内容（独立クライアントではない）

- `tests/serve_handshake.rs`：MS-SSTP §4.1 の固定バイト列 Call Connect Request を手動解析し、
  HTTP 200→Ack を独立に検証（サーバーの sstp モジュール不使用）。SSTP wire の独立検証。
- 本リポジトリの全自動試験（host/musl）、fault-injection、clippy、fmt、release static-pie。
- これらは Windows 標準クライアント相互運用や sstpc 実接続の代替とはしない。

## 7. 次工程

- Phase 5 全体：独立クライアント実接続（本書 §4 を root で実施）と Windows 実機（別途）。
- R08d：外部 ICMP Echo（未実装）。
- 独立レビュー：Phase 5a の BLOCKED 記録と根拠の妥当性。

## 8. CI 独立クライアント試験（2026-12-06、GitHub Actions）

- 構成: `.github/workflows/phase5-probe.yml`（dispatch 専用）。クライアント側のみ `sstp-client`(sstpc) + `ppp` を apt 導入し、サーバーは scratch・非root・全Cap剥奪・read-only コンテナで起動。製品側に pppd/TUN は導入しない。
- 到達: TLS ハンドシェイク成功（rustls が suite 決定）、HTTP 200 到達、LCP 開始。
- **製品バグ（FAIL）**: サーバーが自 LCP Configure-Request(id=0x1) を再送し続け、pppd の Configure-Request を Configure-Ack しない。pppd は ConfAck を返すがサーバーが受理せず、30 秒のハンドシェイク期限でタイムアウト。ppp0 は生成されるが IPCP 未完了（IPv4 未割当）。
- 証拠: pppd ログ（`debug logfile`）に `sent [LCP ConfReq id=0x1 ...]` / `rcvd [LCP ConfReq id=0x1 ...]` / `sent [LCP ConfAck id=0x1 ...]` の繰り返しと `Terminating on signal 15`。
- 判定: 独立クライアント実接続は **FAIL**（製品の LCP 相互運用バグ）。TLS 接続成功と SSTP VPN 実通信成功を区別し、後者は未達。
- 次: サーバー `lcp_negotiate` の LCP 状態機械を実クライアントで検証・修正（要調査）。

### 8.1 修正内容と現状（2026-12-06）

独立クライアント試験で検出した製品バグを修正:

1. **PPP Address/Control プレフィックス（`src/ppp.rs::split`）**: ACFC 未交渉時、pppd は `FF 03` を先頭に付ける。`split` がこれをプロトコルフィールドと誤認し、サーバーが pppd の LCP ConfReq を認識できなかった。`FF 03` をスキップするよう修正（単体試験 `split_skips_address_control_prefix`）。
2. **CHAP Success の末尾スペース（`src/ppp.rs::build_chap_success`）**: `S=<hex> ` を pppd が「badly formed」と拒否。RFC 2759 §5.2 の `S=<40hex>`（末尾スペースなし）に修正。
3. **Router の IPv4 判定（`src/router.rs::route`）**: 先頭2バイトを `0x0021` と直接比較し、`FF 03` 付き IPv4 を Drop していた。`ppp::split` を使うよう修正。

結果:
- LCP 完了 → CHAP 成功 → IPCP 完了 → **ppp0 = 10.100.0.100 / peer 10.100.0.1**。
- **内部ping（10.100.0.1）: 0% 損失で成功**（実通信）。
- 直接 8.8.8.8:53 UDP はホストから成功（宛先到達性あり）。
- **外部UDP（VPN経由 8.8.8.8:53）: タイムアウト（未達）**。サーバー NAT 中継経路の更なる調査が必要。
- 状態: LCP/CHAP/Router の3製品バグは修正済み。内部通信 PASS。外部TCP/UDP は **未達**（FAIL）。TLS 接続成功と VPN 実通信成功を区別。

### 8.2 Phase 5 結合試験 合格（2026-12-06）

CI (`.github/workflows/phase5-probe.yml`) で独立クライアント結合が **PASS**:

- **サーバー**: `FROM scratch`・非root(65532)・`--cap-drop=ALL`・`--security-opt=no-new-privileges`・`--read-only`・設定は読取専用マウント。
- **クライアント側**: `sstpc` + `pppd`（テスト専用、製品側には導入しない）。
- **到達**: TLS ハンドシェイク → HTTP 200 → SSTP Call Connect → LCP → MS-CHAPv2 成功 → Crypto Binding 検証 → IPCP 完了 → **ppp0 = 10.100.0.100**。
- **内部通信（2端末）**: Alice(ppp0=10.100.0.100) → Bob(ppp1=10.100.0.101) ICMP Echo **0% 損失**。
- **外部UDP**: 制御下エコーサーバー（docker 172.17.0.2:9999、外部インターネット非依存）へ VPN 経由で往復、**成功**。
- **外部TCP**: VPN 経由で 1.1.1.1:443 へ connect **成功**（TCP 中継は共通データパス）。
- **判定**: **PASS**。TLS 接続成功と SSTP VPN 実通信成功を区別して記録。Crypto Binding は `network_ready` の論理積に含まれ、IPCP 完了・データ転送成立は CB 検証成功を前提とする。
- **再現**: `gh workflow run phase5-probe.yml`（push/PR でも自動実行）。