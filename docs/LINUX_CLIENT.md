# Linux クライアント接続ガイド（sstpc + pppd）

sstp-usernet v0.1 系へ Linux から接続する手順。通常の直接接続に加え、許可された HTTP CONNECT プロキシを経由して接続する方法を示す。サーバー・クライアントともにソースコード改修は不要。

2026-12-14 の Ubuntu UML 実機試験を基に作成した。試験時のサーバーの基準コミットは `91dfba43`（musl static-pie）。独立クライアントの CI 試験については [PHASE5.md](PHASE5.md) も参照。

> 本文の IP アドレス、FQDN、ユーザー名は説明用であり、実環境の値に置き換えること。プロキシや VPN はネットワーク管理者が許可した接続先・用途に限定する。v0.1.0-alpha.1 は実験版であり、独立したセキュリティレビューなしに本番利用しない。

## 1. 前提条件

### サーバー側

- `sstp-usernet` の設定・起動が完了していること（[README](../README.md)）。
- SSTP サーバーの証明書の SAN に接続時の TLS ホスト名が含まれること。
- クライアントが TCP 443（または指定した待ち受けポート）に到達できること。外部の SNI プロキシや TCP リレーを利用する場合も、TLS は sstp-usernet 自身で終端する。
- ユーザー名とパスワードを登録済みであること。v0.1 では同一ユーザーの同時接続は 1 セッションまで。Windows と Linux を同時に接続する場合は別アカウントを使う。
- VPN クライアントとサーバー上のサービス間の通信は、サーバーの設定で明示的に許可すること。

サーバーの設定例（既存 TOML の対応セクションを編集する。重複セクションを追加しない）：

```toml
[network]
subnet = "10.100.0.0/24"
server_ip = "10.100.0.1"
pool_start = "10.100.0.100"
pool_end = "10.100.0.199"
mru = 1400
client_to_client = false
external_access = true

[network.gateway]
tcp_ports = [22]
udp_ports = []

[egress]
allow_public = false
allow_cidrs = []
deny_cidrs = []
```

この例では仮想ゲートウェイへの TCP 22 を許可し、公開インターネットへの中継と VPN 端末間通信を許可しない。ゲートウェイ中継はサーバーのループバック上の許可されたサービスに接続するため、SSH サーバーもループバックで接続を受け付ける必要がある。

新規ユーザーを登録する場合は `sstp-usernet hash-password --user alice` を実行し、出力される TOML 断片を既存の `users.toml` に安全に追加する。NT ハッシュはパスワード相当の秘密情報であり、出力の公開・Git への登録は禁止。設定ファイルの所有者と最小権限を維持する。

```bash
sudo -u sstp-usernet /usr/local/bin/sstp-usernet check-config \
    --config /etc/sstp-usernet/config.toml
sudo systemctl restart sstp-usernet
```

上記は systemd でサービス名・実行ユーザーを `sstp-usernet` としている場合の例。ユーザー設定は起動時に読み込むため再起動が必要であり、既存接続は切断される。証明書・鍵のホットリロードとは異なる。

### Linux クライアント側

Debian / Ubuntu 系の例：

```bash
sudo apt-get update
sudo apt-get install -y sstp-client ppp openssl
```

PPP インターフェースを作成できるカーネルと `/dev/ppp`、クライアント側の管理権限が必要。これは **クライアント側だけ** の要件であり、サーバー側には TUN/TAP、カーネル PPP、IP フォワーディング、カーネル NAT は不要。

```bash
ls -l /dev/ppp
sstpc --version
pppd --version
openssl version
```

## 2. CA 証明書の準備

テスト CA を使う場合は、サーバーで生成された公開 CA 証明書 `test-ca.crt` を信頼できる経路でクライアントへ転送する。秘密鍵や `users.toml` は転送しない。

CA が DER 形式の場合は PEM に変換する（既に PEM なら変換不要）。

```bash
openssl x509 -inform DER -in test-ca.crt -out sstp-test-ca.pem
openssl x509 -in sstp-test-ca.pem -noout -subject -fingerprint -sha256
sudo install -m 0644 sstp-test-ca.pem /root/sstp-test-ca.pem
```

CA のフィンガープリントを信頼できる別経路でサーバー側の値と照合する。テスト CA はこの接続専用の `--ca-cert` で指定し、システム全体の CA ストアに追加する必要はない。公開 CA などを使用する場合は信頼する CA バンドルを指定する（Debian / Ubuntu の例: `/etc/ssl/certs/ca-certificates.crt`）。

証明書検証を弱める `--cert-warn` は使わない。SSTP の Crypto Binding も維持する。

## 3. 通常の直接接続

まず TLS と名前検証を行う。

```bash
sudo openssl s_client \
    -connect vpn.example.com:443 \
    -servername vpn.example.com \
    -CAfile /root/sstp-test-ca.pem \
    -verify_hostname vpn.example.com \
    -verify_return_error -brief </dev/null
```

`Verification: OK` を確認する。

以下を `sstp-connect.sh` として保存する。実際のユーザー名・証明書名に置き換える。

```bash
#!/bin/bash
set -euo pipefail

VPN_SERVER='vpn.example.com'
VPN_HOST='vpn.example.com'
VPN_USER='alice'
CA_CERT='/root/sstp-test-ca.pem'
LOG_LEVEL=4

read -r -s -p "VPN password: " VPN_PASS
echo

exec sstpc \
    --host "$VPN_HOST" \
    --tls-ext \
    --ca-cert "$CA_CERT" \
    --log-stderr \
    --log-level "$LOG_LEVEL" \
    --user "$VPN_USER" \
    --password "$VPN_PASS" \
    "$VPN_SERVER" \
    noauth \
    refuse-eap \
    refuse-pap \
    refuse-chap \
    refuse-mschap \
    noipdefault \
    ipcp-accept-local \
    ipcp-accept-remote \
    noccp \
    nobsdcomp \
    nodeflate \
    nopcomp \
    noaccomp \
    nodefaultroute \
    nopersist \
    nodetach \
    debug
```

```bash
chmod 700 sstp-connect.sh
sudo ./sstp-connect.sh
```

この例は対話的な試験用。パスワードはシェル履歴やスクリプトへ保存しないが、`--password` はプロセス引数に現れる可能性がある。常用時は利用する sstpc / pppd の対応する資格情報管理手段を確認し、秘密情報へのアクセスを制限する。

主なオプション：

| オプション | 意味 |
| --- | --- |
| `--host` | SSTP HTTP のホスト名や TLS 名などを指定する。内蔵プロキシ使用時は CONNECT 宛先にも影響する |
| `--tls-ext` | TLS ホスト名拡張（SNI）を使用 |
| `--ca-cert` | 信頼する CA ファイル |
| `noauth` | PPP の相手側に PPP 認証を要求しない。サーバーの TLS 検証と、サーバーから要求されるクライアント MS-CHAPv2 認証は維持 |
| `refuse-eap/pap/chap/mschap` | 指定した PPP 認証方式を拒否し、MS-CHAPv2 は拒否しない |
| `noipdefault`, `ipcp-accept-local/remote` | IPCP によるアドレス割当を受け入れる |
| `noccp`, `nobsdcomp`, `nodeflate`, `nopcomp`, `noaccomp` | 試験時の PPP 圧縮関連の設定。v0.1 は MPPE データ暗号化を実装せず、外側 TLS は必須 |
| `nodefaultroute` | VPN にデフォルトルートを設定しない |
| `nopersist`, `nodetach`, `debug` | 自動再接続なし・フォアグラウンド・試験ログ |

直接接続は基本構成例である。今回の手動実機試験では次のプロキシ経由構成を使用した。

## 4. HTTP CONNECT プロキシ経由の接続

### 4.1 TCP 宛先と TLS ホスト名の分離

次の値を使用する例を示す。

| 項目 | 設定例 |
| --- | --- |
| プロキシ接続先 | `192.0.2.20:8088` |
| CONNECT 宛先 | `100.64.0.10:443` |
| TLS SNI / 証明書検証名 | `vpn.example.com` |
| SSTP HTTP Host | `vpn.example.com` |

上記は説明用アドレスであり、実際に利用を許可されたプロキシとサーバーに置き換える。例えば Tailnet などで宛先 IPv4 を指定する構成を想定する。

```bash
sudo openssl s_client \
    -proxy 192.0.2.20:8088 \
    -connect 100.64.0.10:443 \
    -servername vpn.example.com \
    -CAfile /root/sstp-test-ca.pem \
    -verify_hostname vpn.example.com \
    -verify_return_error -brief </dev/null
```

プロキシは TLS を終端しない TCP 中継でなければならない。別の CA が発行したリーフ証明書に置き換わる場合、接続を続けず、正しい透過中継経路を管理者に確認する。プロキシ側の CA を追加することで代替してはならない。

sstpc 自身も `--proxy` をサポートするが、今回の実機では `--host` が CONNECT 宛先にも適用された。

```text
CONNECT vpn.example.com:443 HTTP/1.1
HTTP/1.1 403 Forbidden
vpn_no_ipv4
```

IPv4 指定を要求するプロキシにホスト名を送って拒否された実例である。これは sstp-usernet のサーバー障害ではない。以下の方法では、許可された IPv4 宛先と TLS ホスト名を明確に分離する。

### 4.2 Dante socksify を使う（常駐リレー不要）

```bash
sudo apt-get install -y dante-client
```

Dante の `socksify` は LD_PRELOAD を使って TCP ソケット接続をプロキシ経由にする。名前に反して HTTP CONNECT も利用できる。sstpc 自身の `--proxy` は使用しない。

次のスクリプトは実機で接続確立に到達したスクリプトを基に、アドレスとユーザー名のみ一般化したもの。例えば `sstp-connect-proxy.sh` として保存する。

```bash
#!/bin/bash
set -euo pipefail

VPN_SERVER='100.64.0.10'
VPN_HOST='vpn.example.com'
VPN_USER='alice'
CA_CERT='/root/sstp-test-ca.pem'
LOG_LEVEL=4

read -r -s -p "VPN password: " VPN_PASS
echo

export EVENT_NOEPOLL=1
export EVENT_SHOW_METHOD=1
export HTTP_CONNECT_PROXY=http://192.0.2.20:8088

exec socksify sstpc \
    --host "$VPN_HOST" \
    --tls-ext \
    --ca-cert "$CA_CERT" \
    --log-stderr \
    --log-level "$LOG_LEVEL" \
    --user "$VPN_USER" \
    --password "$VPN_PASS" \
    "$VPN_SERVER" \
    noauth \
    refuse-eap \
    refuse-pap \
    refuse-chap \
    refuse-mschap \
    noipdefault \
    ipcp-accept-local \
    ipcp-accept-remote \
    noccp \
    nobsdcomp \
    nodeflate \
    nopcomp \
    noaccomp \
    nodefaultroute \
    nopersist \
    nodetach \
    debug
```

```bash
chmod 700 sstp-connect-proxy.sh
sudo ./sstp-connect-proxy.sh
```

重要な環境変数：

- `HTTP_CONNECT_PROXY` : Dante が利用する HTTP CONNECT プロキシ。
- `EVENT_NOEPOLL=1` : libevent の epoll バックエンドを無効化する。今回の環境では poll に切り替わり、TCP 接続のタイムアウトが解消した。
- `EVENT_SHOW_METHOD=1` : libevent の選択したバックエンドを表示する。デバッグ用で、常用時は省略可能。

これらはスクリプトから起動されるプロセスの環境にのみ適用される。カーネル全体の epoll やプロキシ設定を変更するものではない。Dante の非同期ソケット処理と epoll の相性が疑われるが、根本原因のコードレベルでの確定はしていない。

今回、poll への切替後の初回試行は PPP ネゴシエーション中に切断され、再試行で次の表示に到達した。

```text
[msg] libevent using: poll
Connected to vpn.example.com
Sending Connect-Request Message
Started PPP Link Negotiation
Sending Connected Message
Connection Established
```

`Connection Established` はクライアント側の表示であり、IPCP 完了やサーバー側の接続成立の証明にはならない。必ず §5 の実通信試験を実施する。socksify 経由の実通信・反復再接続・長時間安定性は今回の記録では未確認。LD_PRELOAD の影響は子プロセスにも及び得るため、相性問題が残る場合は次の socat 構成を用いる。

### 4.3 socat による TCP 中継（実通信確認済み）

```bash
sudo apt-get install -y socat
```

別ターミナルでループバック専用リレーを起動する。

```bash
socat -d -d \
    TCP-LISTEN:18443,bind=127.0.0.1,reuseaddr,fork \
    PROXY:192.0.2.20:100.64.0.10:443,proxyport=8088
```

このリレーは CONNECT 要求の宛先を IPv4 アドレスに固定し、以降の TCP バイト列を中継するだけで TLS を終端しない。ローカル待ち受けを外部に公開しないこと。

```bash
ss -lntp | grep 18443
sudo openssl s_client \
    -connect 127.0.0.1:18443 \
    -servername vpn.example.com \
    -CAfile /root/sstp-test-ca.pem \
    -verify_hostname vpn.example.com \
    -verify_return_error -brief </dev/null
```

§3 の直接接続スクリプトを複製し、`VPN_SERVER='127.0.0.1:18443'` のみに変更する。`VPN_HOST='vpn.example.com'` は維持する。socksify や `--proxy` は使用しない。

```text
sstpc + pppd
  -> 127.0.0.1:18443 (socat)
  -> HTTP CONNECT proxy
  -> authorized remote IPv4:443
  -> sstp-usernet (TLS termination)
```

接続中は socat を稼働させる。試験終了時には SSTP を切断し、リレーを停止する。この方式はアプリケーションのソケット API に介入しないため、socksify の相性問題の切り分けにも利用できる。

## 5. VPN 接続成立と疎通の確認

sstpc を起動したまま、クライアントの別ターミナルで実行する。

```bash
ip -br addr
ip route
ping -c 4 10.100.0.1
ssh alice@10.100.0.1
```

SSH ユーザー名と VPN ユーザー名は独立しているため、SSH 先に実際に存在するアカウントに置き換える。初回接続時の SSH ホスト鍵は信頼できる経路で照合する。

```text
ppp0  UNKNOWN  10.100.0.100 peer 10.100.0.1/32
10.100.0.1 dev ppp0 proto kernel scope link src 10.100.0.100
```

`nodefaultroute` により試験時にはゲートウェイへのポイントツーポイントルートだけが追加された。仮想サブネット全体の通信が必要なら、サーバー側ポリシーと割当範囲を確認したうえで、実際の PPP インターフェースに対応するルートを設定する。例：

```bash
sudo ip route add 10.100.0.0/24 dev ppp0
```

既存のネットワークと重複していないことを事前に確認する。不要になった手動ルートは削除する。インターネット全体へのデフォルトルート変更はこのガイドの試験範囲外。IPv6 は v0.1 のトンネル対象外である。

サーバー側：

```bash
sudo journalctl -u sstp-usernet -n 60 --no-pager
```

正常時の確認項目：

```text
ppp lcp opened
ppp authentication complete (ms-chapv2)
crypto binding verified
sstp session established
```

最後のログとクライアントの PPP IPv4 アドレス、ping・SSH の成功を合わせて判定する。

## 6. トラブルシューティング

| 症状 | 確認・対応 |
| --- | --- |
| `Could not connect to proxy server` | プロキシへの TCP 到達性、CONNECT 宛先、HTTP 応答を確認。IPv4 指定が必要な場合は §4.2/4.3 を参照 |
| `unable to get local issuer certificate` | 正しい CA、PEM 形式、信頼チェーンを確認。検証を無効化しない |
| 証明書の発行元が途中のプロキシに変わる | TLS インスペクションの可能性。SSTP 用の正規の TCP 透過中継経路を確認 |
| socat 接続時に `Connection refused` | `127.0.0.1:18443` のリレーが稼働しているか確認 |
| socksify で `Connect timed out` | `EVENT_NOEPOLL=1` を指定し、`EVENT_SHOW_METHOD=1` でバックエンドを確認。改善しなければ socat と比較 |
| `Unrecoverable SSL error` / `Connection was aborted` | クライアントのエラーだけでは原因を特定できない。サーバー側ログと PPP ログを確認 |
| `user 'alice' already connected` | 同一ユーザーの既存接続を切断するか別アカウントを使用。v0.1 の仕様 |
| `certificate hash mismatch` / `compound mac mismatch` / `nonce mismatch` | Crypto Binding 拒否。CA、実際の TLS 証明書、経路、PPP 認証条件を調査。検証は無効化しない |
| PPP 接続はできるが SSH が通らない | gateway の TCP ポート許可、external_access、サーバーのループバック待ち受け、SSH 認証を確認 |

クライアントログ：

```bash
journalctl -t pppd -n 60 --no-pager
ip -br addr
pgrep -a pppd
```

ログ共有時には認証情報・ホスト固有情報を除去する。切断原因の切り分けには [phase5-probe.yml](../.github/workflows/phase5-probe.yml) の CI 条件も参照できるが、今回の実機では TLS 1.2 固定は必要なかった。

## 7. 実機試験記録（2026-12-14）

環境：Ubuntu UML ゲスト上の sstpc + pppd、Dante `1.4.4+dfsg-1build1`、HTTP CONNECT プロキシ、Tailnet、Debian 13 上の非特権 sstp-usernet。個人環境のホスト名、IP、資格情報、証明書フィンガープリントは掲載しない。VPN 内部のアドレスは既定設定の値を示す。

| 試験 | 結果 |
| --- | --- |
| CONNECT 経由の OpenSSL TLS 1.3、CA・ホスト名検証 | PASS |
| sstpc 内蔵プロキシ + `--host`（IPv4 指定が必要なプロキシ） | FAIL: CONNECT 宛先がホスト名となり HTTP 403 |
| socat + sstpc：SSTP / PPP / MS-CHAPv2 / Crypto Binding | PASS |
| 同一ユーザー多重接続拒否 | PASS: サーバーログで認証・Crypto Binding 成功後の拒否を確認 |
| socat + sstpc：IPCP、PPP IPv4 取得 | PASS: 10.100.0.100、peer 10.100.0.1、MTU 1400 |
| socat + sstpc：ゲートウェイ ICMP Echo | PASS: 4/4、損失 0%、平均 RTT 163.371 ms（当該経路の参考値） |
| socat + sstpc：ゲートウェイ経由の SSH ログイン | PASS |
| socksify 単体での SSH | PASS |
| socksify + sstpc：既定 epoll | FAIL: TCP 接続タイムアウト |
| socksify + sstpc：`EVENT_NOEPOLL=1`（poll） | 一度 PPP 中に切断、再試行で `Connection Established` 到達 |
| socksify + sstpc：IPCP・実データ通信・再接続安定性 | 未確認（追加試験が必要） |
| 外部 TCP/UDP 中継、異なるユーザー間の同時通信、長時間試験 | 今回の Linux 手動試験では未確認 |

この実機試験ではサーバーおよび既存 Linux クライアントのコードを変更せず、証明書検証と Crypto Binding を維持した。socat は実通信まで確認した経路であり、socksify は常駐リレーなしで接続確立まで到達した追加構成である。
