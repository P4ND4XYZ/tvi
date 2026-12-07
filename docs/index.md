# tvi 仕様書

tviは端末でMarkdownやPDFを閲覧し、Markdownを編集・保存できるビューアです。文書を開き、本文を移動・検索する操作、Markdownの編集・保存、設定に使う公開Lua APIを扱います。個別のLuaプラグインや配色プリセットの使い方は対象外です。

## 目次

### 機能仕様

| 文書 | 説明 |
|---|---|
| [Markdown表示](features/markdown.md) | 整形表示と原稿表示の切り替え、UTF-8ファイルの読み込み・自動再読み込み、折り返し、ローカル画像とMermaidの図、起動時のエラー |
| [Markdownの編集と保存](features/editing.md) | 原稿の挿入・削除・取り消し、保存、未保存の変更と外部更新の扱い |
| [Markdownの差分表示](features/vcs-diff.md) | チェックアウト版と作業ファイルを並べ、意味のある変更箇所を確認する |
| [PDF表示](features/pdf.md) | 対応端末、開き方と初回表示、ページ送り、テキスト検索、Luaからの倍率変更と横移動 |
| [文書内の移動](features/navigation.md) | Markdownの本文カーソル、語・空白区切りの移動、スクロール、リサイズ時の閲覧位置の保持 |
| [動作モードと入力](features/modes.md) | NORMAL、VISUAL、INSERT、COMMAND、SEARCHの役割と切り替え、Markdownの文字選択・行選択とコピー |
| [検索](features/search.md) | Markdown・PDFの文字列検索、Markdownのカーソル下の語・選択本文の検索、移動とハイライト |
| [コマンドと終了](features/commands.md) | 保存、再読み込み、終了、ヘルプ、検索ハイライトの解除、Luaで追加したコマンド、コマンドエラー |
| [状態表示とヘルプ](features/status-help.md) | モードや閲覧位置の表示とキー一覧 |
| [診断ログ](features/diagnostic-log.md) | 保存先、ローテーションと保持上限、記録するイベント、デバッグログの有効化 |
| [文書間の移動と復帰](features/links.md) | 対象リンク、文書間の移動と閲覧履歴 |
| [Lua設定と公開API](features/lua.md) | 起動時の設定、VISUALのキーマップ、本文ビュー・文書ハンドル、オーバーレイと管理子プロセス |
| [カラースキーム](features/colorscheme.md) | Luaからの配色変更、指定できる色と装飾 |

### 設計方針

- [モジュール構成と依存関係](design/architecture.md): `session`を中心としたモジュール間の依存と責務、Markdown adapterの境界、[PDFワーカーの処理の流れ](design/architecture.md#pdfワーカーの処理の流れ)と文書の保持期間
- [Lua連携の設計](design/lua-integration.md): Rust・Lua・`session` の役割、ハンドルの有効範囲、非同期通知とコールバック
- [Mermaid表示の設計](design/mermaid.md): 非同期変換とKitty描画の境界、期限と履歴、永続SVGキャッシュ
