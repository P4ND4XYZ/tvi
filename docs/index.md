# tvi 仕様書

## 目的

tviは端末上で文書を読むための閲覧専用ビューアです。Markdownと、WindowsのKitty画像表示対応端末ではPDFを扱います。対応形式のファイルを `tvi <file>` で開き、別のファイルは `ff` で選びます。文書の編集は対象外です。ここではtvi本体の機能と公開APIを扱います。

## 目次

### 機能仕様

| 文書 | 説明 |
|---|---|
| [Markdown表示](features/markdown.md) | UTF-8ファイルの読み込み・自動再読み込み、折り返し、ローカル画像の表示・Mermaidのバックグラウンド変換、起動時のエラー |
| [PDF表示](features/pdf.md) | 対応端末、開き方と初回表示、ページ送り、テキスト検索、Luaからの倍率変更と横移動 |
| [文書内の移動](features/navigation.md) | Markdownの本文カーソルと行頭・行末への移動、スクロール、リサイズ時の閲覧位置の保持 |
| [動作モードと入力](features/modes.md) | NORMAL、VISUAL、COMMAND、SEARCHの役割と切り替え、Markdownの文字選択・行選択 |
| [検索](features/search.md) | Markdown・PDFの検索、一致箇所への移動とハイライト |
| [コマンドと終了](features/commands.md) | コマンドによる終了、ヘルプ、検索ハイライトの解除、コマンドエラー |
| [状態表示とヘルプ](features/status-help.md) | モードや閲覧位置の表示とキー一覧 |
| [診断ログ](features/diagnostic-log.md) | 保存先、ローテーションと保持上限、記録するイベント、デバッグログの有効化 |
| [文書間の移動と復帰](features/links.md) | 対象リンク、文書間の移動と閲覧履歴 |
| [Lua設定と公開API](features/lua.md) | 起動時の設定、VISUALのキーマップ、本文ビュー・形式別の文書ハンドルなどの公開API |
| [カラースキーム](features/colorscheme.md) | Luaからの配色変更、指定できる色と装飾 |

### 設計方針

- [モジュール構成と依存関係](design/architecture.md): `session`を中心としたモジュール間の依存と責務、Markdown adapterの境界、[PDFワーカーの処理の流れ](design/architecture.md#pdfワーカーの処理の流れ)と文書の保持期間
- [Lua連携の設計](design/lua-integration.md): RustとLuaの責務、入力と状態の管理
- [Mermaid表示の設計](design/mermaid.md): 非同期変換と既存の画像表示の境界、PNGキャッシュ
