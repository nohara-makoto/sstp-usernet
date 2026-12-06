# Windows 実機 再現試験手順（Phase 6A / 6B）

- 作成: 2026-12-06
- 目的: Windows 標準 SSTP クライアントで切断を再現し、サーバーログと Windows
  イベントログを時刻で突き合わせる。Phase 6B 後は `10.100.0.1:3389`(XRDP) も検証。
- 前提: サーバー側で `RUST_LOG=info`（最低でも `sstp_usernet=info`）を設定して
  再起動済み。診断ログ（接続開始/認証/Crypto Binding/IPCP/Echo/切断理由）が
  `journalctl -u sstp-usernet` に出る。

> Windows 側ログは「古いイベント」ではなく **今回の再現試験直後** のイベントを
> 時刻で抽出する。接続開始時刻・切断時刻を手元で記録してから抽出する。

## 0. サーバー側ログの準備（Linux, root 一回）

```bash
# サービスに info ログを一時的に有効化（unit を直接編集せず env で上書き）
sudo mkdir -p /etc/systemd/system/sstp-usernet.service.d
sudo tee /etc/systemd/system/sstp-usernet.service.d/override.conf >/dev/null <<'EOF'
[Service]
Environment=RUST_LOG=info
EOF
sudo systemctl daemon-reload
sudo systemctl restart sstp-usernet
```

再現中は別ターミナルで:

```bash
journalctl -u sstp-usernet -f --since "now"
```

## 1. 比較 A: 接続後に通信しない（アイドル）

1. Windows で VPN に接続する。**接続時刻を記録**（例 18:10:00）。
2. 何もしない（ping も通信もしない）。
3. 切断するまで待つ。**切断時刻を記録**。
4. サーバーログの `sstp session established` 〜 `sstp session ended` を確認。
   - `reason="sstp echo timeout"` かつ `last_rx_age_ms` が大きい → keepalive 起因。
   - `reason="closed"` / `eof/io error` → 別要因。

## 2. 比較 B: 接続後に 10.100.0.1 へ継続 ping

1. VPN 接続（接続時刻を記録）。
2. 継続 ping を実行:

   ```powershell
   ping -t 10.100.0.1
   ```

3. 切断時刻を記録し、サーバーログを確認。
   - ping 継続中は `rx_frames` が増え `last_rx_age_ms` が小さいまま維持されるはず。
   - それでも切断するなら keepalive 以外の要因を疑う。

## 3. Windows イベントログ抽出（直近の再現分のみ）

PowerShell で **直近 15 分** の RasClient / RemoteAccess イベントを時刻付きで抽出:

```powershell
$since = (Get-Date).AddMinutes(-15)
Get-WinEvent -FilterHashtable @{LogName='Application'; StartTime=$since} -ErrorAction SilentlyContinue |
  Where-Object { $_.ProviderName -match 'RasClient|RemoteAccess' } |
  Sort-Object TimeCreated |
  Format-List TimeCreated, Id, LevelDisplayName, Message
```

特定の接続に絞る場合は、記録した接続時刻の前後でさらに絞る:

```powershell
$from = Get-Date '2026-12-06 18:09:50'
$to   = Get-Date '2026-12-06 18:25:00'
Get-WinEvent -FilterHashtable @{LogName='Application'; StartTime=$from; EndTime=$to} |
  Where-Object { $_.ProviderName -match 'RasClient' } |
  Sort-Object TimeCreated | Format-List TimeCreated, Id, Message
```

## 4. プロファイル設定の確認

```powershell
# 全体
Get-VpnConnection -Name "My SSTP VPN" | Format-List *

# 暗号化レベル（MPPE 未使用時の相互運用性）
Get-VpnConnection -Name "My SSTP VPN" | Select-Object Name, TunnelType, EncryptionLevel, SplitTunneling, AuthenticationMethod

# 必要時のみ Optional を試す（外側 TLS 検証・CB は弱めない）
Set-VpnConnection -Name "My SSTP VPN" -EncryptionLevel Optional

# スプリットトンネル比較
Get-VpnConnection -Name "My SSTP VPN" | Select-Object SplitTunneling
Set-VpnConnection -Name "My SSTP VPN" -SplitTunneling $true
Add-VpnConnectionRoute -ConnectionName "My SSTP VPN" -DestinationPrefix "10.100.0.0/24"
```

`EncryptionLevel` は `Required` を基本とし、`Optional` 変更時は Windows バージョンと
実際の交渉結果（サーバーログの LCP/認証）を記録する。PAP 等への切替や証明書検証の
無効化は行わない。

## 5. サーバーログとの時系列突き合わせ

- サーバー: `journalctl -u sstp-usernet --since "<接続時刻>" --until "<切断時刻>"`
- 手順 3 の Windows イベントと、`sstp session established` / `ipcp opened` /
  `received sstp echo ...` / `sstp session ended (reason=...)` の時刻を並べる。
- 切断が keepalive 起因か、TLS/TCP EOF か、上位要因かを `reason` と `last_rx_age_ms`
  `rx_frames` で判定する。

## 6. Phase 6B 完了後: XRDP 中継の検証

`[network.gateway] tcp_ports = [3389]` を設定したサーバーで:

1. VPN 接続。
2. `10.100.0.1:3389` へ RDP 接続（mstsc で `10.100.0.1:3389`）。
3. サーバーログにゲートウェイ中継の TCP 接続が記録されることを確認。
4. サービスが無く接続拒否/タイムアウトしても **VPN セッション全体は切断されない**
   ことを確認（`sstp session ended` が出ない）。

```powershell
# RDP 接続先の疎通確認（TCP 3389）
Test-NetConnection -ComputerName 10.100.0.1 -Port 3389
```