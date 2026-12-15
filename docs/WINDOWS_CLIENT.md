# Windows クライアント接続ガイド（Windows 標準 SSTP）

sstp-usernet v0.1 系へ Windows の標準 VPN クライアントから接続する手順。追加の VPN クライアント、ドライバー、専用エージェントは不要。信頼済み CA のサーバー証明書を使用する場合は、通常の SSTP VPN プロファイル設定だけで接続できる。

Linux クライアントについては [LINUX_CLIENT.md](LINUX_CLIENT.md)、Windows 実機試験の詳細は [PHASE6.md](PHASE6.md) を参照。本書はそれらの試験記録と 2026-12-14 の追加検証時に得られた証明書・プロキシ設定上の知見をまとめたもの。

> IP アドレス、FQDN、ユーザー名は説明用。実際の値に置き換えること。ネットワーク管理者が許可した経路・用途で利用する。v0.1.0-alpha.1 は実験版であり、独立したセキュリティレビューなしに本番利用しない。

## 1. 前提条件

### サーバー側

- sstp-usernet の設定・起動が完了していること（[README](../README.md)）。
- Windows から証明書の SAN と一致する FQDN で TCP 443 に到達できること。
- TLS は sstp-usernet 自身が終端する。外部 SNI プロキシ、ロードバランサー、ポート転送を使用する場合は TCP パススルーとし、TLS インスペクションや HTTPS リバースプロキシによる再終端を行わない。
- VPN 用のユーザー名・パスワードを登録していること。NT ハッシュをクライアントへ渡さない。
- v0.1 では同一ユーザーの同時接続は 1 セッションまで。Windows と Linux を同時に使用する場合は別アカウントを用意する。
- VPN 内部から利用するサービスは明示的に許可する。

スプリットトンネルで仮想ゲートウェイ上の SSH / RDP を利用するサーバー設定例（既存 TOML の該当セクションを編集し、セクションを重複させない）。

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
tcp_ports = [22, 3389]
udp_ports = []

[egress]
allow_public = false
allow_cidrs = []
deny_cidrs = []
```

必要なポートだけを許可する。仮想ゲートウェイへの TCP 中継はサーバーホストのループバック上の許可されたサービスに接続する。SSH や XRDP 等は別途インストール・起動し、ループバックから接続を受け付ける設定が必要。

VPN ユーザーの追加には `sstp-usernet hash-password --user alice` を使い、生成された TOML 断片を既存の `users.toml` に安全に反映する。NT ハッシュはパスワード相当の秘密情報として扱い、ログや Git へ掲載しない。設定ファイルの所有者と最小権限を維持する。

systemd サービスとして導入している場合の例：

```bash
sudo -u sstp-usernet /usr/local/bin/sstp-usernet check-config --config /etc/sstp-usernet/config.toml
sudo systemctl restart sstp-usernet
```

ユーザー・ネットワーク設定の変更は再起動が必要であり、既存 VPN 接続は切断される。証明書・秘密鍵のホットリロードとは異なる。

### Windows クライアント側

- Windows の標準 VPN 機能（SSTP、MS-CHAPv2）を使用する。
- VPN プロファイルは接続する Windows ユーザーのコンテキストで作成する。本書の例は現在のユーザー用プロファイルであり、`-AllUserConnection` は指定しない。
- マシン全体の CA 信頼ストアや hosts ファイルを変更する場合は管理者権限が必要。
- VPN 接続前にサーバー証明書の信頼チェーン、名前、有効期限、失効確認を満たすこと。

## 2. 証明書と名前解決

| 証明書の種類 | Windows 側の作業 |
| --- | --- |
| Windows が既に信頼する公開 CA の証明書 | 通常は追加の CA 登録不要。完全な証明書チェーン、FQDN、失効確認を確認 |
| 組織内 CA の証明書 | 未登録の場合は管理者の承認のもとで正しいルート・中間 CA を登録 |
| sstp-usernet の init が生成するテスト CA | テスト端末限定でルート CA を登録。失効確認の制約あり（§2.3） |

### 2.1 テスト CA を信頼する（検証環境限定）

サーバー側で生成された公開 CA 証明書 `test-ca.crt` を信頼できる経路で Windows に転送する。秘密鍵・認証ファイルは転送しない。現在の init が生成するテスト CA ファイルは DER 形式。

Windows の管理者 PowerShell でファイルの SHA-256 を確認し、サーバー側で独立に確認した値と比較する。

```powershell
Get-FileHash -Algorithm SHA256 -Path .\test-ca.crt
```

サーバー側の比較例：

```bash
sha256sum /etc/sstp-usernet/test-ca.crt
```

同一の DER ファイルであることを確認してから登録する。

```powershell
$ca = Import-Certificate -FilePath ".\test-ca.crt" -CertStoreLocation Cert:\LocalMachine\Root
$ca | Select-Object Subject, Thumbprint, NotAfter
```

登録時の Thumbprint を記録する（Windows の証明書ストアを特定する識別子。上で比較した SHA-256 ファイルハッシュとは別）。試験後の削除に用いる。

GUI では `certlm.msc` を開き、「信頼されたルート証明機関」→「証明書」へインポートしてもよい。サーバーのリーフ証明書ではなく、そのテスト CA を登録する。

ローカルコンピューターのルート CA 信頼は他のアプリケーションにも影響するため、不明な CA やネットワークから取得した未検証の CA を登録してはならない。

### 2.2 DNS / hosts と TCP 到達性の確認

VPN サーバーの FQDN が証明書の SAN と一致していなければならない。

```powershell
Resolve-DnsName vpn.example.com
Test-NetConnection vpn.example.com -Port 443
```

DNS がまだ用意されていない隔離試験に限り、管理者が hosts ファイル（`C:\Windows\System32\drivers\etc\hosts`）に実際のサーバー IP と証明書名の対応を追加できる。

```text
192.0.2.10 vpn.example.com
```

このアドレスは説明用。既存の hosts ファイルを上書きせず、試験用に追加した行だけを試験後に削除する。

### 2.3 証明書の失効確認

CA を信頼ストアに登録しても、証明書失効確認が成功するとは限らない。

現行の内蔵テスト CA は常設 CA サービスや CRL 配布を提供しない。2026-12-14 の Windows 検証では Schannel を使用する curl の通常の TLS 確認で次のエラーが観測された。

```text
CRYPT_E_NO_REVOCATION_CHECK (0x80092012)
```

これは失効確認を実施できなかったことを示す。失効済みであることを意味するエラーではない。

```powershell
curl.exe -V
curl.exe -v --noproxy "*" https://vpn.example.com/
```

上記の直接接続試験は直接経路が許可されている場合に限定する。一般的な GET 要求は SSTP 要求ではないため、TLS が成功しても HTTP 400 などが返ることがある。これを VPN 接続成功と混同しない。

通常運用では以下で解決する。

- Windows が信頼でき、失効情報を確認できる公開 CA または組織内 CA の証明書を使用する。
- サーバーが必要な中間証明書を提示し、失効情報の配布先（CRL / OCSP 等）へクライアントが接続前から到達できることを確認する。
- Windows の時刻、証明書有効期限、SAN、ネットワークポリシーを確認する。

内蔵テスト CA だけで Windows の厳格な失効確認条件を満たすことは保証していない。失効確認を無効化する設定を通常手順として採用しない。TLS の検証や Crypto Binding は必須であり、サーバー側で無効化できない設計である。

## 3. 標準 VPN プロファイルの作成

### 3.1 GUI で作成

Windows 10 / 11 の「設定」→「ネットワークとインターネット」→「VPN」→ VPN を追加。画面名は OS の版や表示言語で異なる。

| 設定項目 | 設定値 |
| --- | --- |
| VPN プロバイダー | Windows（ビルトイン） |
| 接続名 | sstp-usernet |
| サーバー名またはアドレス | vpn.example.com（証明書と一致する FQDN） |
| VPN の種類 | SSTP（Secure Socket Tunneling Protocol） |
| サインイン情報 | ユーザー名とパスワード |
| 認証 | MS-CHAPv2 のみ |

保存後、必要に応じて VPN アダプターのプロパティの「セキュリティ」で SSTP と MS-CHAPv2 を確認する。PAP、CHAP、EAP、MS-CHAPv1 は本サーバーの v0.1 の認証方式ではない。

### 3.2 PowerShell で作成（推奨）

接続するユーザーの Windows PowerShell で、各行を個別に実行する。既存 VPN プロファイルとの名前の重複を確認する。

```powershell
Get-VpnConnection
Add-VpnConnection -Name "sstp-usernet" -ServerAddress "vpn.example.com" -TunnelType Sstp -AuthenticationMethod MSChapv2 -EncryptionLevel Required -SplitTunneling -PassThru
Add-VpnConnectionRoute -ConnectionName "sstp-usernet" -DestinationPrefix "10.100.0.0/24" -PassThru
Get-VpnConnection -Name "sstp-usernet" | Format-List Name,ServerAddress,TunnelType,AuthenticationMethod,EncryptionLevel,SplitTunneling,ConnectionStatus
```

ゲートウェイのみ必要な場合は `10.100.0.1/32` を指定する選択肢もある（[PHASE6.md](PHASE6.md) の初期実機試験）。既存ネットワークと VPN サブネットの重複は事前に解消する。

`EncryptionLevel Required` は実機検証で使用した初期設定。v0.1 は PPP の MPPE データ暗号化そのものを実装していないため、Windows のプロファイルが MPPE を要求して PPP のネゴシエーションが失敗すると確認された場合に限り、[README](../README.md) の相互運用手順に従って次を検討する。

```powershell
Set-VpnConnection -Name "sstp-usernet" -EncryptionLevel Optional -PassThru
```

これは PPP レベルの設定であり、外側の SSTP TLS を解除するものではない。組織のセキュリティポリシーが許可する場合に限る。接続失敗の原因を確認せずに変更する必要はない。

### 3.3 接続

Windows の VPN 一覧から `sstp-usernet` を選んで接続し、登録した VPN ユーザー名・元のパスワードを入力する。Windows ログオン資格情報や SSH のパスワードとは独立している。

保存済みプロファイルを利用する場合は以下で Windows 標準の接続ダイアログを開ける。

```powershell
rasphone.exe -d "sstp-usernet"
```

パスワードをコマンドラインやスクリプトへ平文で記載しない。

## 4. プロキシ環境での注意

通常の直接接続では追加のプロキシ設定は不要。

組織管理のプロキシ環境では、VPN 接続先への経路が許可され、TLS が sstp-usernet まで透過的に到達する必要がある。通常の HTTPS リバースプロキシや証明書を置換する TLS インスペクションは SSTP Crypto Binding と整合しない。

2026-12-14 の追加検証では、WinHTTP は直接接続設定だったが、ユーザー側の Internet Settings に HTTP プロキシが設定されており、VPN のテスト用 FQDN が除外対象に含まれていなかった。ネットワーク管理者が許可した直接経路に対し、対象 FQDN の除外を確認することで切り分けた。Windows のバージョンやポリシーによりプロキシの適用条件は異なる。

読み取り専用の設定確認：

```powershell
netsh winhttp show proxy
Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Internet Settings' | Select-Object ProxyEnable,ProxyServer,ProxyOverride,AutoConfigURL
```

許可された直接接続が必要な場合は Windows のプロキシ設定で VPN の FQDN だけを適切に除外する。既存の除外対象を失わないようにし、設定変更前の値を記録する。企業のプロキシや TLS ポリシーを無断で変更しない。

Linux の `socksify` / `socat` を利用した CONNECT 宛先 IP と TLS 名の分離手順は [LINUX_CLIENT.md](LINUX_CLIENT.md) を参照。Windows 標準クライアントについて、同じ CONNECT 宛先の独立指定方法を実機検証したわけではない。

## 5. 接続成立と疎通確認

接続中に Windows 側で以下を実行する。

```powershell
Get-VpnConnection -Name "sstp-usernet"
ipconfig /all
route print -4
ping.exe -n 4 10.100.0.1
Test-NetConnection 10.100.0.1 -Port 22
ssh alice@10.100.0.1
```

SSH ユーザー名はサーバー OS に実際に存在するものを指定する。初回 SSH 接続時はホスト鍵を信頼できる経路で確認する。SSH クライアントは Windows の OpenSSH Client 機能が利用可能な場合に使用する。

RDP / XRDP をサーバー側で設定し許可している場合の追加試験：

```powershell
Test-NetConnection 10.100.0.1 -Port 3389
mstsc.exe /v:10.100.0.1
```

サーバー側のログ（systemd サービスの場合）：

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

Windows の接続状態、VPN IPv4 アドレス、必要なルート、実データ通信、サーバー側ログを合わせて判定する。VPN プロファイルが作成できただけでは接続成功ではない。

### 5.1 フルトンネル（IPv4 インターネット出口・任意）

既定の試験手順はスプリットトンネルである。許可された IPv4 インターネット出口として利用する場合に限り、サーバー側で `network.external_access = true`、`egress.allow_public = true`、適切な egress ACL を設定し、VPN を切断した状態で以下を実行する。

```powershell
Set-VpnConnection -Name "sstp-usernet" -SplitTunneling $false -PassThru
```

再接続後、ルートと許可された外部宛先への通信を確認する。

```powershell
route print -4
curl.exe -4 https://api.ipify.org
```

出口 IP はサーバー側の実際の外部出口と比較する。上記 URL は例であり、組織で許可された確認先を使用する。TCP / UDP 中継にホスト側 IP forwarding やカーネル NAT は不要。外部 ICMP Echo はサーバー環境の Ping Socket 許可に依存する。

v0.1 は IPv4 のみを中継する。IPv6 が通常回線を流れる可能性や、DNS の実際の経路も考慮する。全通信を必ず VPN に閉じ込める機能（キルスイッチ等）を保証するものではない。

スプリットトンネルへ戻す場合は切断してから次を実行し、再接続する。

```powershell
Set-VpnConnection -Name "sstp-usernet" -SplitTunneling $true -PassThru
```

## 6. トラブルシューティング

| 症状 | 確認・対応 |
| --- | --- |
| TCP 443 へ到達しない | DNS、待ち受け、許可された経路、TCP パススルー、FW を確認 |
| 証明書が信頼されない | CA ストア、証明書チェーン、SAN、期限を確認 |
| CRYPT_E_NO_REVOCATION_CHECK (0x80092012) | 失効情報の確認条件を調査（§2.3）。信頼登録だけで解決するとは限らない |
| VPN 接続時の 0x800704D4 等 | 到達性、TLS、プロキシ、Windows イベントログ、サーバー側ログを確認。番号だけで原因を決めない |
| 接続先の証明書がプロキシの CA に置き換わる | TLS 終端・検査の有無を確認し、許可された TCP 透過中継を利用する |
| 認証失敗 | MS-CHAPv2、VPN ユーザー名・パスワード、アカウントの有効化、ロックアウト状態を確認 |
| Crypto Binding 拒否 | 実際の TLS 証明書・PPP 認証を調査。検証を無効化しない |
| user already connected | 同一ユーザーの既存接続を切断するか別アカウントを利用（v0.1 の仕様） |
| Connected だがゲートウェイに到達しない | IPCP IPv4 割当、スプリットトンネルのルート、重複ネットワークを確認 |
| ping は成功するが SSH / RDP は失敗 | gateway の許可ポート、external_access、対象サービスのループバック待ち受け、アプリの認証を確認 |

Windows 側のサービス状態とイベントを確認する（読み取り専用）。

```powershell
Get-Service SstpSvc,RasMan
Get-WinEvent -FilterHashtable @{LogName='Application'; ProviderName='RasClient'; StartTime=(Get-Date).AddMinutes(-15)} -ErrorAction SilentlyContinue | Select-Object -First 15 TimeCreated,Id,Message
```

環境によってイベントの記録先・プロバイダーが異なる場合はイベントビューアーから確認する。ログを公開するときはユーザー名、ホスト名、IP、認証情報などの環境固有情報を除去する。

## 7. 試験終了後の復旧

試験用の設定だけを元に戻す。共用端末や管理対象端末の既存設定は変更しない。

1. VPN を切断し、不要になった試験用プロファイルを削除する。

   ```powershell
   rasdial.exe "sstp-usernet" /disconnect
   Remove-VpnConnection -Name "sstp-usernet"
   ```

2. 試験時だけ追加したテスト CA を削除する。管理者 PowerShell で、§2.1 の登録時に記録した Thumbprint と Subject を確認する。試験用に新規登録した CA で、他用途では使用していないことを確認してから削除する。

   ```powershell
   $thumbprint = Read-Host "Test CA thumbprint"
   Get-Item "Cert:\LocalMachine\Root\$thumbprint"
   Remove-Item "Cert:\LocalMachine\Root\$thumbprint" -Confirm
   ```

3. hosts の試験用追加行、プロキシ除外の試験用追加設定を元に戻す。元の値を保存していない場合は管理者と確認して復旧する。

4. 過去の切り分けで失効確認を変更していた場合は、必ず元の状態へ復旧する。2026-12-14 の追加検証では `NoCertRevocationCheck` が一時的に試されたが、これだけでは接続問題が解消しなかった。通常接続の必須手順ではない。

   状態確認（管理者 PowerShell）：

   ```powershell
   reg.exe query "HKLM\SYSTEM\CurrentControlSet\Services\SstpSvc\Parameters" /v NoCertRevocationCheck
   ```

   元は値が存在せず、自分の試験で新規追加したことが確認できる場合のみ、次でその値を削除して元に戻す。元から存在した設定や組織ポリシーは管理者の指示に従う。

   ```powershell
   reg.exe delete "HKLM\SYSTEM\CurrentControlSet\Services\SstpSvc\Parameters" /v NoCertRevocationCheck /f
   ```

   適用には Windows の再起動などが必要になる場合がある。既存 VPN や他のサービスへの影響を考慮して実施する。元の検証ポリシーに復旧したことを確認する。

## 8. 実機試験記録

[PHASE6.md](PHASE6.md) に記録された Windows 標準 SSTP クライアントの試験結果。

| 試験項目 | 結果 |
| --- | --- |
| Windows 標準 SSTP 接続、MS-CHAPv2、Crypto Binding | PASS |
| IPCP / IPv4 割り当て | PASS |
| 仮想ゲートウェイへの ICMP Echo | PASS |
| ゲートウェイ経由の SSH ログイン | PASS |
| XRDP / RDP | PASS |
| スプリットトンネル | PASS |
| IPv4 外部 TCP / UDP 中継（フルトンネル） | PASS |
| 1 GB 双方向転送・往復後の SHA-256 一致 | PASS（2026-12-10、基準コミット 4553ca4） |
| 長時間アイドル、再接続、実機の複数端末間通信 | 上記実機記録では未確認 |

2026-12-14 の追加検証では、内蔵テスト CA の信頼登録、Schannel による失効確認エラー、プロキシ設定の切り分けが行われた。失効確認を元の状態に戻した後の Windows 接続再試験は、本書作成時点の記録では未確認。これらの診断結果は、既存の信頼済み証明書を用いた Windows 実機試験の PASS とは区別する。

## 9. 関連資料

- [Linux クライアント接続ガイド](LINUX_CLIENT.md)
- [Windows 実機試験記録（Phase 6）](PHASE6.md)
- [README（サーバー導入・Windows SSTP・フルトンネル）](../README.md)
- [設計仕様 AGENTS.md](../AGENTS.md)
- Microsoft Learn: [Add-VpnConnection](https://learn.microsoft.com/powershell/module/vpnclient/add-vpnconnection)
- Microsoft Learn: [Add-VpnConnectionRoute](https://learn.microsoft.com/powershell/module/vpnclient/add-vpnconnectionroute)
- Microsoft Learn: [Import-Certificate](https://learn.microsoft.com/powershell/module/pki/import-certificate)
- Microsoft Learn: [Windows 証明書関連エラーコード](https://learn.microsoft.com/windows/win32/com/com-error-codes-4)
- Microsoft Open Specifications: [MS-SSTP](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-sstp/)

標準機能で接続できることを優先し、証明書検証・Crypto Binding を維持する。専用 Windows クライアントやサーバー側コード改修は不要。
