# Phase 6 — Windows 標準 SSTP クライアント相互運用（実機証跡）

- 作成：2026-12-07
- 対象コミット（実機確認済みベースライン）：`e7824f1`
- バイナリ SHA-256：`de2fadce2fb85aa2bbc6e28780cee9e01bf8dccacae91edf2426ec718ecb5d5c`
- バイナリサイズ：7,479,648 bytes（x86_64-unknown-linux-musl, static-pie, PT_INTERP=0, DT_NEEDED=0）
- 前提：サーバーは非特権・全 Capability 剥奪・読取専用ルートで稼働。HAProxy は TLS パススルー（SNI）で 443→8443。Windows はスプリットトンネル（`10.100.0.1/32` のみ VPN 経由）。

## 1. 実機試験結果（PASS）

| 項目 | 結果 |
| --- | --- |
| Windows 標準 SSTP 接続 | **PASS** |
| MS-CHAPv2 認証 | **PASS** |
| Crypto Binding | **PASS** |
| IPCP / 仮想 IP 10.100.0.100 | **PASS** |
| 仮想ゲートウェイ 10.100.0.1 | **PASS** |
| スプリットトンネル（10.100.0.1/32） | **PASS** |
| ICMP Echo（10.100.0.1） | **PASS**（4/4, RTT 5–6ms） |
| SSH TCP 接続（22） | **PASS** |
| SSH 暗号鍵交換 | **PASS** |
| SSH keyboard-interactive 認証 | **PASS** |
| SSH 対話型シェル | **PASS** |
| XRDP による RDP 接続（3389） | **PASS**（ユーザー確認） |

SSH 実機ログ（抜粋）：

```text
debug1: Connection established.
debug1: Remote protocol version 2.0, remote software version OpenSSH_9.6p1 Ubuntu-3ubuntu13.20
Authenticated to 10.100.0.1 ([10.100.0.1]:22) using "keyboard-interactive".
debug1: Entering interactive session.
Welcome to Ubuntu 24.04.5 LTS
makoto@rd-aristowork-com:~$
```

## 2. 根本原因と修正（実機で解消を確認）

- 症状：Windows 標準クライアントで ICMP Echo は成功するが、TCP（SSH/RDP）接続で VPN セッション全体が切断（`reason=nat fatal`）。
- 診断ログ（`125fd1a` ベースライン）で確定：
  `stack sink send failed task="stack-inject" error=invalid IP packet: wire::Error kind=InvalidInput`
- 根本原因：serve.rs の GatewayLocal 経路が `nat.inject(data[2..])` と PPP フレームを素朴に2バイト除去していた。Windows の PPP フレームは Address/Control（`FF 03`）プレフィックスを持ち、`data[2..]` はこれを残すため、netstack の `IpPacket::new_checked` が InvalidInput を返し、inject タスクが致命的エラーとしてセッションを終了していた。
- 修正（`e7824f1`）：
  1. `Route::GatewayLocal` が `ppp::split` で検証済みの IPv4 パケットを運び、serve.rs がそのまま inject（再スライス廃止）。
  2. stack-inject で InvalidInput は個別破棄（レート制限ログ＋破棄カウンタ＋セッション継続）、BrokenPipe/チャネル閉鎖のみ致命的と区別。`start_send` は InvalidInput 後も Sink がクリーンで再利用可能（netstack-smoltcp 0.2.5 実装で確認）。
  3. 解析不能時も `pkt_len`・生先頭バイト・解析可能ヘッダ・エラーを記録。
- 実機で SSH/RDP 通信が成立し、修正が有効であることを確認。

## 3. 恒久回帰試験

- `tests/gateway_invalid_pkt.rs`（維持必須）:
  - `ff03_prefixed_syn_reaches_the_stack`：FF03 付き TCP SYN で SYN-ACK（InvalidInput 回帰）。
  - `malformed_packets_are_dropped_and_session_survives`：不正 version・長さ不一致・切り詰め後にセッション維持、正常 TCP・ping 成功。
- 関連：`tests/gateway_relay.rs`（9）、`tests/gateway_windows_syn.rs`（1）、`tests/gateway_stress.rs`（1）。

## 4. 診断ログの秘密非出力（再確認）

- 診断ログに NT ハッシュ・パスワード・TLS 秘密鍵・認証応答・HLAK・通信ペイロードは出力しない。
- `pkt: header` / `pkt: dropped (InvalidInput)` の `raw` はクライアントパケット先頭の最大24バイト（IPv4 ヘッダ＋ポート相当）のみで、サーバー秘密は含まない。ペイロードは記録しない。
- 認証完了ログはユーザー名のみ（`ppp authentication complete (ms-chapv2)`）。

## 5. 未実施・BLOCKED（維持）

- **PENDING（未実施）**: 長時間接続、アイドル維持（10分以上）、再接続、TCP 大量転送、RDP 切断後の VPN 維持、直接 443 待ち受けと SNI の比較（T12）。
- **BLOCKED**: OCI コンテナ試験（docker/podman/nerdctl 無し）、CI 新規実行（課金上限）、Ping Socket 実機、Windows 2 台同時相互通信。

## 6. ベースライン記録

- 実機確認済みベースライン：`e7824f1` / SHA-256 `de2fadce…` / 7,479,648 bytes。
- 次回更新時もゲートウェイ許可ポート `[22, 3389, 4200]` を維持。
- 追加機能開発には進まず、安定化と試験証跡の整理を優先する。