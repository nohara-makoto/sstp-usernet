開発環境を別VPSへ移行した。

最初に AGENDA.md、AGENTS.md、docs/HANDOFF.md、docs/PROGRESS.md、docs/TEST_MATRIX.md を読み、現在の開発状況を把握すること。

現在の環境はRAM約1GiB、Swap 2GiBの小型VPSである。

まず環境調査を行い、旧環境との相違点、利用可能なビルド・試験条件を確認する。

低メモリ環境のため、全回帰試験と最終musl完全静的ビルドをGitHub Actionsへ移管するCI構成を検討・提示すること。

既存の試験要件や安全性を弱めてはならない。

調査結果とCI構築計画を報告するまで、Phase 7a-3cの本体改修には着手しないこと。
