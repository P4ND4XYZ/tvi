# Lua設定と公開API

[目次に戻る](../index.md)

Luaでtviを設定し、キーの割り当て、コマンド、本文ビューの操作を追加できます。

## 起動時の設定

| OS | 設定ファイル |
|---|---|
| Windows | `%LOCALAPPDATA%\tvi\init.lua` |
| Linux | `$XDG_CONFIG_HOME/tvi/init.lua` あるいは `~/.config/tvi/init.lua` |

起動時に該当する `init.lua` を読み込みます。`--config` は設けません。設定ファイルがなければ通常どおり起動し、エラーがあればファイル名と理由を通知して、既定の操作で閲覧を続けられるようにします。

`require` は設定ディレクトリを基準に解決します。

## 公開API

| API | 動作 |
|---|---|
| `tvi.keymap.set(mode, keys, callback, opts)` | モード別にキーを登録する。`opts.desc` は操作の説明 |
| `tvi.command.add(name, callback, opts?)` | COMMANDモードから実行する[コマンドを登録する](#コマンドの登録) |
| `tvi.colorscheme.set(styles)` | [カラースキーム](colorscheme.md)全体を置き換える |
| `tvi.ui.current_view()` | フロートではなく現在の本文ビューを取得する |
| `tvi.ui.supports_pdf()` | このセッションで[PDF表示](pdf.md)に対応していれば `true` |
| `tvi.ui.notify(message)` | 状態欄の通知だけを更新する |
| `view:document()` | 表示中の[文書ハンドル](#文書ハンドル)を返す。文書がないときだけ `nil`、ビューが閉じているときはLuaエラー |
| `view:cursor_position()` | 表示中の本文カーソルの端末セル座標 `{row, col}`。本文カーソルが表示されないときは `nil` |
| `view:leave_visual()` | VISUALの選択だけを解除し、カーソルを保ってNORMALへ戻る |
| `tvi.process.run(program, opts)` | 指定のプログラムをシェルを介さず同期実行する。`opts.args` は文字列の配列、`opts.cwd` は作業ディレクトリ（いずれも省略可） |
| `tvi.process.spawn(program, opts?)` | シェルを介さず起動し、[管理子プロセス](#管理子プロセス)との入出力を非同期で処理する |
| `tvi.json.encode(value)` / `tvi.json.decode(text)` | UTF-8の[JSON値](#json)とLua値を変換する |
| `view:open_file(path)` | 絶対パスを指定してそのビューで開く。Markdownは成功時に `true, nil`、その場での失敗時は `false, err`、PDFの読み込み開始時は `true, nil, true` を返す |
| `view:open_float(opts)` | ビューに紐づくフロートを開き、ハンドルを返す |
| `tvi.net.listen_local(port, on_line)` | `127.0.0.1` の指定ポートで受信する。成功時はハンドル、失敗時は `nil, err` |
| `listener:close()` | 受信を終了してポートを解放する。閉じたハンドルで何度呼んでもよい |
| `float:update(opts)` / `float:close()` | そのフロートの表示を更新・終了する |
| `tvi.ui.open_overlay(opts)` | 入力を受け取らない[オーバーレイ](#オーバーレイ)を開き、ハンドルを返す |

キーマップの `mode` は `normal`・`visual`・`command`・`search` です。MarkdownのINSERTは登録対象外です。
同じモードでは、本体の既定操作や利用者が登録済みの操作と同じキー列は登録できません。
ただし、MarkdownのNORMALの `h`・`l`・`←`・`→`・`v`・`V`、VISUALの `y`、NORMAL・VISUALの `^`・`$`・[`w`・`b`・`W`・`B`](navigation.md#キーバインド)・[`*`・`#`](search.md#基本の流れ) は、同じモードのLuaキーマップを優先します。
キー列が操作に一致しても、より長いキー列の先頭なら、次のキーを最大300ミリ秒待ちます。
COMMANDとSEARCHでは文字入力・編集・確定・キャンセル用のキーを変更せず、未使用のショートカットを登録できます。
修飾キーや特殊キーは `<C-x>`（Ctrl-x）、`<F2>` のように書きます。`<` 自体を割り当てる場合は `<lt>` と書きます。

取得したビューハンドルはフォーカスが移っても対象が変わりません。`open_file` は失敗しても文書や閲覧履歴を変更しません。
未保存の変更がある場合、`open_file` と `open_vcs_diff` は `false, err` を返します。[離脱・差分表示の拒否](editing.md#保存と終了と再読み込み)を参照してください。

### 選択のキーマップと本文カーソル

`tvi.keymap.set("visual", keys, callback, opts)` はMarkdownのVISUALの文字選択・行選択の両方で有効です。通常文字からなるキー列も登録でき、選択中にそのキー列を入力すると `callback(path, range)` が呼ばれます。ほかのモードのコールバックは引数を取りません。

- `path` は `doc:path()` と同じUTF-8絶対パスです。
- `range` は読み込み済みの元ファイル上の `{start_line, start_col, end_line, end_col}` です。行とUTF-8バイト列は1始まりで、元ファイル順に並び、終端は含みません。端点の間にあるMarkdown記号や改行は含みます。たとえば `**太字**x` の太字のみを選ぶと `(1,3)–(1,9)`、`x` まで選ぶと `(1,3)–(1,12)` です。
- 行選択の範囲は先頭の選択行の1列目から始まり、最後の選択行のMarkdown記号や改行も含みます。最後の選択行にLFまたはCRLFがあれば次の行の1列目、なければファイル末尾が終端です。
- `view:cursor_position()` の座標はtvi表示領域左上を `(1,1)` とし、スクロールや折り返しを反映します。VISUALでは移動側の端点を指し、コールバック内から取得できます。PDF、入力欄、フロートやヘルプの表示中など、本文カーソルが見えないときは `nil` です。
- `view:leave_visual()` は文字選択・行選択のどちらでも実際に解除したときだけ `true` を返します。NORMAL・COMMAND・SEARCHでは `false` を返して何も変えません。フロートは閉じません。閉じたビューではLuaエラーです。

### コマンドの登録

`name` は空白・制御文字・コロンを含まない単語です。
[組み込みコマンドとその別名](commands.md#コマンド一覧)、登録済みの名前、不正な引数はLuaエラーになります。

`opts.document_types` には、表示形式の `"md"`・`"pdf"` を配列で指定できます。`opts` または `document_types` を省略すると全形式が対象になります。

### 文書ハンドル

`view:document()` でハンドルを取得し、`doc:type()` で表示形式を確認してから形式別の操作を使います。

| API | 形式 | 動作 |
|---|---|---|
| `doc:type()` | 共通 | 取得時の表示形式を `"md"` または `"pdf"` で返す |
| `doc:path()` | 共通 | 文書のUTF-8絶対パス、取得できない場合は `nil, err`。相対パスで起動した場合も絶対パスを返し、実体のパスへの変換や大文字・小文字の統一はしない |
| `doc:project_root(opts?)` | 共通 | 文書のディレクトリから上へ、`opts.root_markers` のいずれかを含む最も近いディレクトリを探す。既定のマーカーは `{ ".git" }`。該当なしなら文書のディレクトリ。成功時は絶対パス、失敗時は `nil, err` |
| `doc:links()` | Markdown | 対象リンクを出現順に返す。各候補は `id`、`label`、`target` を持つ |
| `doc:resolve_link(id)` | Markdown | リンク先の絶対パスを `path, nil`、失敗時は `nil, err` として返す。リンク先の存在は確認しない |
| `doc:scroll_to_line(line)` | Markdown | 元ファイルの1始まりの行へ本文をスクロールする。指定行に選べる文字があればカーソルも移す。戻り値なし |
| `doc:toggle_markdown_view()` | Markdown | [整形表示と原稿表示](markdown.md#整形表示と原稿表示の切り替え)を切り替える |
| `doc:open_vcs_diff(opts?)` | Markdown | [差分表示](vcs-diff.md)を非同期で開く |
| `doc:close_vcs_diff()` | Markdown | 差分表示を閉じるか、準備中の要求を取り消す。閉じていれば何もしない。戻り値なし |
| `doc:next_diff()` / `doc:prev_diff()` | Markdown | 次／前の変更箇所を選ぶ。実際に選んだときだけ `true`。非表示、差分なし、指定方向の端では `false` |
| `doc:zoom()` | PDF | 現在表示している倍率を返す。`1.0` は本文幅に合わせた表示 |
| `doc:set_zoom(scale)` | PDF | 倍率の変更を要求する。受付時は `true, nil`、即時拒否は `false, err`。変更が反映されるまで `zoom()` は以前の倍率を返す |
| `doc:pan_x(columns)` | PDF | 本文を横に移動する。Luaの整数型だけを受け付け、正は右、負は左、端で止まる。戻り値なし |

Markdown専用メソッドはPDFハンドルになく、PDF専用メソッドはMarkdownハンドルにありません。
文書ハンドルは取得元のビューでその文書を表示している間だけ有効です。
無効なハンドルでは `path`・`project_root`・`resolve_link` は `nil, err` を返します。`set_zoom`・`open_vcs_diff`・`toggle_markdown_view` は `false, err`、他の文書メソッドはLuaエラーになります。

### Markdown表示の切り替え

`doc:toggle_markdown_view()` は引数を取りません。明示的な `nil` などを渡すとLuaエラーになります。引数が正しければ2値を返し、成功時は `true, nil`、無効なハンドルや切り替えを拒否した場合は `false, err`（理由の文字列）です。自動通知は行いません。
通常のMarkdown本文をNORMALで開いているときに使えます。差分表示の準備中・表示中・閉じる途中や、フロート・確認画面・ヘルプで本文を操作できない間は拒否します。未保存でも使え、同じ有効なハンドルで繰り返し切り替えられます。

既定キーはありません。たとえば `init.lua` に次のように登録します。

```lua
tvi.keymap.set("normal", "z", function()
    local doc = tvi.ui.current_view():document()
    if not doc or doc:type() ~= "md" then return end
    local ok, err = doc:toggle_markdown_view()
    if not ok then tvi.ui.notify(err) end
end)
```

### 差分表示の完了

`doc:open_vcs_diff(opts?)` は新規受付時に `true, nil`、準備中・表示中に再度呼んだ場合は `false, nil`、即時拒否時は `false, err`（理由の文字列）を返します。重複した呼び出しでコールバックは置き換わりません。

任意の `opts.on_complete(count, err)` は、最初の有効な表示状態が確定した後にUIスレッドで一度だけ呼ばれます。その中で文書メソッドを呼び出せます。
フロートを表示していること自体では完了を保留しません。フロートのキー操作から比較を開き、完了コールバックでそのフロートを閉じることもできます。

| 結果 | コールバックの引数 |
|---|---|
| 比較成功 | `count, nil`。連続する変更をまとめた箇所数。0件でも差分表示を開く |
| 基準版に同じパスがない | `nil, {kind = "base_path_missing", message = "File not found in base revision."}`。通常表示のまま |
| その他の失敗 | `nil, {kind = "comparison_failed", message = ...}`。通常表示のまま |

### PDFの読み込み結果

PDFで第3戻り値が `true` の場合は、開く要求を受け付けた段階です。実際に表示できたときに文書を切り替え、要求元のフロートがあれば本体が閉じます。失敗すると元の文書・閲覧履歴・フロートを保ち、状態欄に理由を表示します。フロートを閉じるか、別の文書に移ると、待機中の要求は表示に反映されません。

### PDFの倍率と横移動

`set_zoom(scale)` は有限の正のLua数値（整数または浮動小数点数）を受け付けます。
[描画制限](pdf.md#倍率と横移動)を外れる倍率は拒否します。
受付後に失敗した場合は以前の倍率とページを維持し、状態欄に通知します。

`pan_x` は現在の表示に対する操作です。倍率変更の反映前に呼んだ場合は以前の表示を移動します。ページの表示準備ができていない場合や、数値文字列・`1.0` などの浮動小数点数・引数の省略など、Lua整数型以外を渡した場合はLuaエラーになります。

### 元ファイルの行への移動

`doc:scroll_to_line(line)` に渡すのは、折り返し後の表示行ではなく、読み込み済みの元ファイルの行番号です。`view:open_file(path)` でMarkdownを開いた直後に移動する場合は、`view:document()` で新しいハンドルを取得してから呼び出します。

- Luaの整数型だけを受け付けます。数値文字列、`120.0` などの浮動小数点数、`nil` や引数の省略などは `scroll_to_line: line must be an integer` のLuaエラーになります。
- 0以下は先頭行、行数を超えた指定は末尾行として扱います。LF・CRLFのどちらでも末尾の改行自体は次の行に数えず、空ファイルでは何もしません。
- 指定行の内容が最初に表示される位置を、文書の範囲内で本文領域の中央に寄せます。画像として表示されているMermaidでは、開始フェンスを図の上端、終了フェンスを下端とし、その間は元の行の位置に応じて図の中を移動し、同じように中央に寄せます。表示されない行は次の表示位置へ、後続がなければ手前の最後の表示位置へ移動します。本文の表示がなければ移動しません。

### 外部コマンドの結果

`tvi.process.run` は起動したコマンドの終了を待ち、`{ stdout, ok, code }` を返します。
`stdout` はNULを含む出力をそのまま保持するLua文字列です。
`ok` は終了成功時だけ `true`、`code` は終了コードがない場合は `nil` です。
実行できなかった場合は `nil, err` を返し、実行ファイルが見つからなければ `err.kind == "not_found"` です。
`err.message` に理由が入ります。

### 管理子プロセス

`tvi.process.spawn(program, opts?)` は成功時に `child, nil`、起動できない場合に `nil, err` を返します。`args`・`cwd` と起動エラーの形式は `run` と共通です。実行ファイルを名前だけで指定すると絶対パスのPATH項目から探します。Windowsでは `.exe` / `.com` を直接起動し、`.cmd` / `.bat` は実行しません。同時に管理できる子は16個までです。

| オプション | コールバックの引数 |
|---|---|
| `on_stdout(bytes)` / `on_stderr(bytes)` | 各ストリームの断片。行やUTF-8文字の境界で分かれるとは限らない。NULも保持する |
| `on_error(err)` | 非同期I/Oや子の監視に失敗した理由。`err.kind` は `stdin`、`stdout`、`stderr`、`wait` のいずれかで、`err.message` に理由が入る |
| `on_exit(result)` | 出力通知の後に1回呼ぶ。`result.ok` は終了成功時だけ `true`（終了要求を処理した場合は `false`）。`result.code` は取得できたOSの終了コード、`result.terminated` は管理側が終了要求を処理した場合に `true` |

コールバックは省略でき、指定したものは本文の選択・検索入力・フロート中もtviのUIスレッドで呼び出します。ストリームごとの順序は保持しますが、標準出力と標準エラーの間の順序は保証しません。コールバック自体が時間のかかる処理を行わないようにしてください。コールバックのLuaエラーは状態欄に通知し、処理を継続します。

| メソッド | 動作 |
|---|---|
| `child:write(data)` | バイト列を順に送るキューへ全量を受け付けたら `true, nil`。閉鎖・満杯などは一部も受け付けず `false, err`（理由の文字列）。未完了分は子ごとに1 MiB・32回分まで。受付は相手への到達を保証しない |
| `child:close_stdin()` | 受付済みの書き込みを送り終えてからEOFを渡す。以降の `write` は拒否する |
| `child:terminate()` | 受付済みの未完了書き込みを打ち切り、終了を要求する。繰り返し呼べる |

ハンドルを破棄しても子はtviの管理下に残ります。tviの終了時や `init.lua` の読み込み失敗時には管理子を停止・回収します。停止範囲とOSの制約は[プロセス連携の設計](../design/lua-integration.md#管理子プロセス)を参照してください。

### JSON

`tvi.json.encode` は1個のJSON値を改行を付けずに返します。`decode` は1個の値を読みます。不正なJSON、無効なUTF-8、未対応のLua値、深すぎる入れ子はLuaエラーです。文字列キーのテーブルはオブジェクト、1から連続した整数キーのテーブルは配列です。空テーブルは既定でオブジェクトですが、読み込んだ空配列は再エンコードしても配列です。JSONの `null` は `tvi.json.null` で表します。Lua整数型に収まらない数値はLuaの浮動小数点型になり、精度が落ちることがあります。

### フロートの表示項目

| 項目 | 内容 |
|---|---|
| `title` | 枠に表示するタイトル |
| `header` | 本文をスクロールしても残る任意の1行 |
| `lines` | 本文に表示する文字列の配列 |
| `focus_line` | `lines` 内の1始まりの強調行。見える位置までスクロールし、`false` で強調を解除する |
| `on_key(float, key)` | 作成時に指定する入力コールバック。`key.name` はキー名、`key.text` は入力文字 |

`float:update` は指定された表示項目だけを更新し、`lines` を渡した場合は本文全体を置き換えます。位置とサイズは自動です。
初版はフロート1枚までとし、表示中に2枚目を開く操作は拒否します。閉じたハンドルで別のフロートは操作できません。
入力やエラー時の動作は[動作モードと入力](modes.md)を参照してください。

### オーバーレイ

本文の隅に補助情報を1枚だけ表示します。状態欄・入力欄を除く範囲に収め、収まらない行や長い文字列は切り詰めます。本文操作、カーソル、モード、自動再読み込みや受信の条件は変えません。配色は入力フロートと共通です。併用時に重なった場合は入力フロートが手前です。重なる本文画像やPDFのタイルは一時的に非表示になり、重ならなくなると再表示します。

| 項目 | 内容 |
|---|---|
| `anchor` | `"top_left"`、`"top_right"`（既定）、`"bottom_left"`、`"bottom_right"` |
| `border` | 枠を描くか。既定は `true`。狭い端末では枠を省く |
| `title` | 省略または空文字なら非表示。タイトルのない枠は上辺を描かない |
| `lines` | 文字列の配列。既定は空。スクロールやキー操作はない |

`overlay:update(opts)` は指定された項目だけを更新し、`lines` は全置換します。`overlay:close()` は何度呼んでも構いません。閉じた枠の更新と、表示中に別の枠を開く操作はLuaエラーです。
