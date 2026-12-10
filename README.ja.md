# sstp-usernet（日本語）

最小構成、非特権、完全ユーザースペースの SSTP VPN サーバーです。

- シングル静的 musl バイナリ（Rust）
- Windows 標準 SSTP クライアント対応（MS-CHAPv2 + Crypto Binding）
- VPN クライアント間の仮想 IPv4 L3 ルーター
- 外部 TCP/UDP 中継（ユーザースペース NAT）、オプションの非特権 ICMP Echo 中継
- TUN/TAP なし、カーネル PPP なし、raw ソケットなし、追加の能力（capability）なし

設計方針は `AGENDA.md`（原則）と `AGENTS.md`（v0.1 仕様）を参照してください。

## クイックスタート

```bash
./sstp-usernet init
./sstp-usernet check-config --config ./config/config.toml
./sstp-usernet serve --config ./config/config.toml
```

`init` は `config/`、`users.toml`、テスト用 CA + サーバー証明書、秘密鍵を作成します。
テスト証明書は公開的に信頼されていません。`test-ca.crt` はテスト用 Windows マシンにのみ登録してください。本番では信頼済み証明書を使用してください（`init` の既存証明書モード、または PEM ファイルを差し替えてホットリロード）。

ユーザー追加：

```bash
./sstp-usernet hash-password --user NAME
```

出力された TOML 断片を `users.toml` にマージしてください。

## Windows 標準 SSTP クライアント

1. 設定 → ネットワークとインターネット → VPN → VPN の追加。
2. VPN プロバイダー：Windows（組み込み）；接続名：任意；サーバー名またはアドレス：証明書と一致する FQDN；VPN の種類：SSTP；サインイン情報の種類：ユーザー名とパスワード。
3. VPN ユーザー名と、元のパスワードを入力（サーバーは NT ハッシュのみ保持）。
4. 認証：MS-CHAPv2 のみ。MPPE が必須のプロファイルの場合、`Set-VpnConnection -EncryptionLevel Optional` を試してください（外側の TLS は依然として適用されます）。

PowerShell 例（初回プロファイル）：

```powershell
Add-VpnConnection -Name "My SSTP VPN" -ServerAddress "vpn.example.com" `
  -TunnelType Sstp -AuthenticationMethod MSChapv2 -EncryptionLevel Required -PassThru
```

スプリットトンネル（内部サブネットのみ）：

```powershell
Set-VpnConnection -Name "My SSTP VPN" -SplitTunneling $true
Add-VpnConnectionRoute -ConnectionName "My SSTP VPN" -DestinationPrefix "10.100.0.0/24"
```

### フルトンネル（IPv4 インターネット出口）

スプリットトンネルでは VPN サブネット宛ての通信のみがトンネルを通り、それ以外は通常の接続を使用します。フルトンネルでは、クライアントの IPv4 インターネット通信も VPN 経由となり、外部 IPv4 の TCP/UDP はサーバーホストから出て行きます。使用するには、先に VPN を切断し、PowerShell で次を実行してから再接続してください。

```powershell
Set-VpnConnection -Name "My SSTP VPN" -SplitTunneling $false
```

`-Name` には実際の VPN プロファイル名を指定してください。要件と注意:

- サーバー側: `network.external_access = true`、`egress.allow_public = true` が必要で、宛先は egress ACL（`egress.allow_cidrs` / `deny_cidrs`）で許可されている必要があります。拒否された宛先は中継されません。
- 出口方向の通信は sstp-usernet のユーザー空間 NAT が中継します（サーバープロセスが通常の OS TCP/UDP ソケットを生成）。ホスト側の IP Forwarding や iptables による NAT 設定、追加の Linux Capability は sstp-usernet のためには不要です。
- 接続中に出口アドレスを確認できます（通常接続ではなくサーバーホストのアドレスになるはずです）:

  ```powershell
  curl.exe -4 https://api.ipify.org
  ```

- IPv6 はトンネルでは搬送されず、クライアントの IPv6 トラフィックは通常の（VPNを経ない）経路から直接出て行く場合があります。
- 外部 ping（VPN 外アドレスへの `ping`）は環境依存です（非特権 Ping Socket の権限。下記参照）。TCP/UDP 出口はこれに依存しません。
- スプリットトンネルに戻すには、切断して `Set-VpnConnection -Name "My SSTP VPN" -SplitTunneling $true`（プロファイル名は実際のもの）を実行し、再接続してください。

## 外部 ping（オプション）

外部 ICMP Echo は Linux の非特権 Ping Socket
（`AF_INET / SOCK_DGRAM / IPPROTO_ICMP`）を使用します。オプションです。

- `icmp_echo = "auto"`（既定）：起動時にプローブ。利用不可なら外部 ping のみ無効化。
- `enabled`：ソケット生成不可なら起動エラー。
- `disabled`：ソケットを作成しない。

要件：実行ユーザーのグループが `/proc/sys/net/ipv4/ping_group_range` で許可されており、コンテナランタイムが許可していること。サーバーは sysctl を変更せず、能力を追加せず、raw ソケットにフォールバックしません。利用不可でも TCP/UDP と内部 ping は動作します。

```bash
cat /proc/sys/net/ipv4/ping_group_range
```

## 証明書

サーバーは起動時に証明書と秘密鍵を読み込み、定期的に再読み込みします（`tls.reload_interval_sec`、既定 30秒）。有効な新しい組は新規接続にのみ適用され、既存接続とその Crypto Binding は旧世代のまま維持されます。不正な更新は旧世代を維持します。PEM ディレクトリをマウントしてください（個別ファイルの subPath マウントは非推奨）。

## コンテナ（非特権）

```bash
docker run --rm --cap-drop=ALL \
  --security-opt=no-new-privileges --read-only \
  -p 127.0.0.1:8443:8443/tcp \
  -v "$PWD/config:/config:ro" \
  sstp-usernet
```

コンテナ設定で `listen = "0.0.0.0:8443"` を設定してください。TUN なし、追加の能力なし。

## CI

`docs/CI.md` を参照。短回帰（`ci.yml`）、監査/SBOM（`audit.yml`）、独立クライアント統合（`phase5-probe.yml`）、長時間稼働（`soak.yml`、自己ホストの `sstp-soak`。サーバーを再起動せず 24h を 4×360 分に分割）。

## 既知の制限（v0.1）

- IPv4 のみ。IPv6、L2、マルチキャスト/ブロードキャスト中継は未対応。クライアントの IPv6 トラフィックはトンネルでは搬送されず、通常の（VPNを経ない）経路から直接出て行く場合があります。
- 外部 ICMP は Echo のみ。traceroute や一般 ICMP NAT は未対応。外部 ping は環境依存（非特権 Ping Socket の権限）で、利用不可の場合は外部 ping のみ無効化され、TCP/UDP と内部 ping は動作します。
- OCI コンテナでの実行は未検証（`docs/OCI_TEST_PROCEDURE.md` 参照）。
- 状況の詳細は `docs/PHASE6.md` と `docs/TEST_MATRIX.md` を参照。

## セキュリティ上の注意

- サーバーは平文パスワードではなく NT Password Hash（`MD4(UTF-16LE(password))`）のみを保持します。ハッシュはパスワード同等の機密です。`users.toml` は `0600` 等で保護し、Git にコミットしないでください。
- MS-CHAPv2 には既知の弱点があります。正しい TLS 終端と Crypto Binding が必須であり、無効化できません。MPPE によるデータ暗号化は v0.1 で未実装です。
- IP データ転送は認証（MS-CHAPv2 + Crypto Binding + IPCP）完了後にのみ許可されます。不正なパケット/ユーザー/MAC は拒否（フェイルクローズ）。
- 送信元 IP の偽装は拒否されます。セッションに割り当てられた IPv のみを受け付けます。
- ゲートウェイ中継（`[network.gateway]`）は明示的に許可されたローカル TCP/UDP ポートのみを `127.0.0.1` 経由で中継します。`127.0.0.0/8` への直接中継は拒否されます。
- ログにパスワード、ハッシュ、鍵、パケットペイロードは含まれません。
- 証明書/秘密鍵のホットリロードは PEM ファイルを `tls.reload_interval_sec`（既定 30秒）ごとにポーリングします。更新が見えるよう、ディレクトリ単位でマウントしてください（subPath での個別ファイルマウントは非推奨）。

## 実機検証状況

- PASS（Windows 標準 SSTP クライアント、実機）：接続確立、MS-CHAPv2、Crypto Binding、IPCP、仮想ゲートウェイへの ICMP Echo、SSH（22）、XRDP/RDP（3389）、IPv4 インターネット出口（ユーザーモード NAT 経由の外部 TCP/UDP）、および 1 GB ファイルの双方向転送（往復 `diff` 差分なし、転送前後 SHA-256 完全一致、ダウンロード表示速度 5.22 MB/s）。最新検証ベースライン：コミット `4553ca4`、バイナリ SHA-256 `e8096b4e60316321a000167f696a169ae54fde6736bb520bbaf3fe7311e2c176`（musl static-pie）。そのセッションのサーバー journal では約22分間・約160万フレームを処理し、クライアントからの正常切断（`reason=closed`）で終了。`writer queue full` / `nat fatal` 終了は0件。`docs/PHASE6.md` セクション7および `docs/INVESTIGATION_BULK_TRANSFER_DISCONNECT.md` 参照。
- 実機未検証：Windows 2台の相互通信、Windows での純粋な長時間アイドル（ローカル30分アイドル試験は PASS）、再接続、直接 443 待ち受けと SNI パススルーの比較、Ping Socket 実環境（権限依存）、OCI コンテナ実行。
- 依存関係監査：GitHub Actions の `cargo audit` は勧告なしで PASS。全文は `docs/AUDIT_v0.1.0-alpha.1.md`（yanked な `serde` のロック警告や既知の CI 課題を含む）。
- 未最適化：性能最適化（smoltcp バッファサイズ、CHUNK サイズ、TCP_NODELAY、TLS バッチ処理）は v0.2.0+ での課題。`docs/PERFORMANCE_CANDIDATES.md` 参照。

## 実験的リリース

これは **実験的プレリリース（v0.1.0-alpha.1）** です。`AGENTS.md` で記述された最小限の SSTP VPN 機能を実装しています。本番利用には独立したセキュリティレビューなしには使用しないでください。新機能は凍結されており、安定性・セキュリティ・可搬性の改善のみが受け入れられます。