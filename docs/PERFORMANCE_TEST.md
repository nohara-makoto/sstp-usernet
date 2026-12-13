# 独立クライアントによる性能試験手順（iperf3）

## 1. 位置づけ

スクリプトクライアント（`tests/phase7_measure.rs`）による測定は、
ACK方式とビルド種別に強く依存するため製品性能の代表値とはしない
（`docs/oci-test-results.md`「TCP性能測定の妥当性検証」参照）。
真のバルク転送性能は、独立クライアント
（Windows標準SSTPクライアント、または `sstpc` + `pppd`）と
iperf3で測定する。本書はその手順と、本ホストでの可否記録である。

## 2. 本ホスト（mail / Debian 13）での可否: BLOCKED

実測（2026-12-13）:

| 要件 | 状態 |
|---|---|
| `iperf3` | 未インストール（apt候補はあるが導入にはrootが必要） |
| `sstpc` | 未インストール |
| `pppd` | setuid root だが実行にはgroup `dip` が必要で現在ユーザーは非所属 |
| `/dev/ppp` | 存在するが、pppインタフェース生成には特権が必要 |
| sudo | エージェント実行環境からは不可（パスワード必須） |
| Podman rootless | TUN/ppp生成に必要な権限が無く、追加権限は禁止方針 |

また本ホストはメールサーバーと共存しており、特権クライアントの導入・
カーネルモジュール操作は行わない。したがって本ホストでは
**独立クライアントによる性能試験はBLOCKED**とする。
自作TCP試験クライアントの拡張では代替しない（測定ハーネスの制約が
本件の論点であるため）。

## 3. 実施場所の要件

以下いずれかの、管理者準備済みの環境で実施する:

- GitHub Actions ランナー（既存 `.github/workflows/phase5-probe.yml` の
  資産を流用。クライアント側のみ特権を許容し、製品サーバーは
  scratch・非root・全Cap剥奪・read-onlyコンテナのまま）
- 管理者権限を持つ独立した試験VM（本番・メールサーバーとは分離）

## 4. 手順（sstpc + pppd + iperf3）

製品側は phase5-probe と同一構成（scratchコンテナ、test CA、dummy資格情報、
許可CIDRに試験先を明示）で起動し、クライアント側で:

```bash
# クライアント導入（管理環境のみ）
apt-get install -y sstp-client ppp iperf3
modprobe ppp

# iperf3サーバー（試験先ホスト、iperf3 -s -p 5201）
# サーバーを起動し、sstpc + pppd で接続（phase5-probe の手順を流用）
sstpc --ca-cert test-ca.pem --user alice --password <pass> \
  --tls-ext --host localhost 127.0.0.1:18443 -- \
  noauth nobsdcomp nodeflate nopcomp noaccomp debug logfile /tmp/pppd.log &
# ppp0 に IPv4 が付与されるまで待機し、試験先 /32 のみ ppp0 経由に経路追加
ip route replace <iperf3サーバーIP>/32 dev ppp0
```

測定項目:

| 項目 | コマンド例 | 記録 |
|---|---|---|
| 単一TCPストリーム | `iperf3 -c <srv> -t 30` | ビットレート、再送回数 |
| 複数ストリーム | `iperf3 -c <srv> -P 4 -t 30` | 合計ビットレート |
| 双方向 | `iperf3 -c <srv> -d -t 30` | 上下それぞれのレート |
| UDP | `iperf3 -c <srv> -u -b 100M -t 30` | レート、ジッタ、損失率 |
| 製品資源 | サーバーPIDの `/proc/<pid>/status`（VmRSS/Threads）・`fd`数・`%CPU` | アイドル/接続中/転送中/切断後 |

併せて記録する事項: 転送量・方向・同時フロー数・クライアントRTT
（`ping` の内部ping）、TCP Window（`ss -ti` の cwnd/rwnd）、
クライアント／サーバーのCPU使用率、製品バイナリのSHA-256とcommit。

## 5. Windows標準クライアントの場合

Windows VM 2台（クライアント＋iperf3サーバー到達確認用）でも同項目を
測定する。TunnelType=Sstp、AuthenticationMethod=MSChapv2 とし、
MPPE要件により `EncryptionLevel Required` で接続できない場合は
`Optional` を記録した上で試験する（`AGENTS.md` 7.5参照）。
製品の性能値として扱う前に、クライアント側スタックの律速
（Windows既定のウィンドウ等）を分離すること。

## 6. 未検証事項（この手順が整備されても残るもの）

- pasta/slirp4netns 固有の転送性能（名前付きNW計測とは区別する）
- 同時多数セッション時の性能・資源（本製品の `max_clients` 範囲内）
- 長時間転送時の性能劣化・リーク（24h Soakとは別軸）
