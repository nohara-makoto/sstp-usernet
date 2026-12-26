# WSTP の接続分離方針

対象は R41 の SOCKS5 TCP CONNECT 経路（基準コミット `bdf9bfecd5f4c98faaa34ff568f922d35e8d8eba`）。UDP ASSOCIATE と SSTP のパケット転送は対象外とする。

## 設計判断

v0.2.0 では複数の CONNECT を一つの Engine.IO セッションに集約しない。個々の通信で起きた受信停滞、TCP 再送待ち、セッション終了の影響を、その通信の範囲に抑えることを優先する。

例えば大容量転送と対話通信が同時に進む場合、大容量転送の TCP に欠落が生じても、対話通信はその欠落の再送を待たずに自分の TCP からデータを受け取れる。共有 TCP 上では、論理ストリームごとに受信ウィンドウを設けても TCP の順序待ち（Head-of-Line Blocking）が全ストリームに及び得る。

SOCKS5 の両端で TCP を終端し、区間ごとにバイト列を中継する。元の TCP セグメントを別の TCP に載せる方式で起こる二重再送の問題と、複数の通信が下位 TCP を共有する場合の順序待ちは区別する。

## 実装上の境界

Front と Server は複数の接続を扱う。Front は CONNECT ごとに接続ファクトリを呼び、新しい Engine.IO クライアントを生成する。Yamux 試験構成では各セッション内の中継に論理ストリームを1本使い、フロー制御と方向別の終了処理を利用する。設定上のストリーム上限は実際の使用本数を表さない。クライアントの Yamux 経路はビルド機能 `yamux-poc` と実行時の `--yamux` を要する。

| 経路 | 別 CONNECT との分離 | 同一 CONNECT 内の動作 |
| --- | --- | --- |
| WebSocket | 個別の Engine.IO クライアントと WebSocket | 持続的な双方向通信 |
| Long Polling | 個別の Engine.IO クライアントと reqwest 接続プール | ハンドシェイク、GET、POST がそのプールを利用する。TCP の再利用、複数本の利用、張り替えがあり得る |

Long Polling の分離単位は HTTP クライアントの接続プールである。直結時は異なる CONNECT が同じプール経由で TCP を共用しない。TCP の本数や存続期間は固定しない。プロキシやロードバランサーが別区間で通信を再集約する可能性があるため、経路全体の分離は配備ごとに確認する。

## コストと限界

接続ごとにハンドシェイク、ソケット、バッファ、タスクが必要となる。同時接続数が増えると FD とメモリの消費が増える。プロセス、CPU、帯域、ネットワーク機器は共有されるため、他接続の遅延や障害を完全には排除できない。将来プール共有や多重化を検討する際は、資源節約と障害範囲の変化を併せて評価する。

## 根拠と受入確認

以下はソース確認の結果。実行時のソケット観測は未実施。

- [SOCKS5 の受付と中継](../wstp/src/socks5.rs)、[接続ファクトリとオプション](../wstp/src/cli.rs)、[Engine.IO の生成](../wstp/src/engine_client.rs)、[Yamux の中継](../wstp/src/yamux_poc.rs)
- [Cargo.lock](../Cargo.lock) と配布アーカイブの SHA-256 を照合。[socketio-next 0.2.1](https://crates.io/crates/socketio-next/0.2.1) の src/engineio/builder.rs（http_settings、build_polling）、http.rs（Http::new）、transports/polling.rs（with_client、GET、POST）および [reqwest 0.13.5](https://crates.io/crates/reqwest/0.13.5) の src/async_impl/client.rs を確認。依存関係や接続ファクトリの変更時は再確認する。

R42 では同じ Front から同じ宛先へ複数の CONNECT を同時に維持し、Polling 固定で匿名化したセッション識別子、HTTP バージョン、GET/POST、TCP 接続識別子と生存期間を照合する。異なるセッションが同じ TCP 接続を共用していないか確認する。同じポート番号の時間差再利用は別接続として扱う。一方の受信を停止した間も他方が進むか、遅延と転送量を記録する。直結とプロキシ経由を別集計とし、観測できない区間は未確認とする。
