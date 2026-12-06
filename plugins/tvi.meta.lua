---@meta _

---@alias Tvi.KeymapNonVisualMode "normal" | "command" | "search"
---@alias Tvi.KeymapMode Tvi.KeymapNonVisualMode | "visual"

---@class Tvi.VisualRange
---@field start_line integer 元ファイル上の開始行（1始まり）。
---@field start_col integer 元ファイル上の開始列（1始まりのUTF-8バイト位置）。
---@field end_line integer 元ファイル上の終了行（1始まり）。
---@field end_col integer 元ファイル上の終了列（1始まりのUTF-8バイト位置、半開の終端）。

---@class Tvi.CursorPosition
---@field row integer tviの表示領域上端からの1始まりの行。
---@field col integer tviの表示領域左端からの1始まりの端末セル列。

---@class Tvi.KeymapOptions
---@field desc? string キー一覧に表示する操作の説明。

---@class Tvi.KeymapApi
---@field set fun(mode: Tvi.KeymapNonVisualMode, keys: string, callback: fun(), opts?: Tvi.KeymapOptions) | fun(mode: "visual", keys: string, callback: fun(path: string, range: Tvi.VisualRange), opts?: Tvi.KeymapOptions) モード別にキーを登録します。VISUALではUTF-8絶対パスと元ファイル順の選択範囲を渡します。

---@alias Tvi.DocumentType "md" | "pdf"

---@class Tvi.CommandOptions
---@field document_types? Tvi.DocumentType[] 実行時の文書の表示形式。省略時は全形式です。

---@class Tvi.CommandApi
---@field add fun(name: string, callback: fun(), opts?: Tvi.CommandOptions) 引数を取らないコマンドを登録します。名前の重複や不正な引数はLuaエラーです。

---@class Tvi.UiApi
---@field current_view fun(): Tvi.View 現在の本文ビューを取得します。
---@field notify fun(message: string) 状態欄の通知を更新します。
---@field supports_pdf fun(): boolean このセッションでPDFを表示できるかを返します。
---@field open_overlay fun(opts: Tvi.OverlayOptions): Tvi.Overlay 入力を受け取らないオーバーレイを開きます。表示中ならLuaエラーです。

---@class Tvi.OverlayOptions
---@field anchor? "top_left"|"top_right"|"bottom_left"|"bottom_right" 本文領域内の隅。既定は top_right。
---@field border? boolean 枠を描くか。既定は true。
---@field title? string タイトル。省略または空文字のときは非表示。
---@field lines? string[] 本文の行。更新時に指定すると全置換します。

---@class Tvi.Overlay: userdata
---@field update fun(self: Tvi.Overlay, opts: Tvi.OverlayOptions) 指定した項目だけを更新します。閉じたハンドルではLuaエラーです。
---@field close fun(self: Tvi.Overlay) 表示を閉じます。繰り返し呼べます。

---@class Tvi.Listener: userdata
---@field close fun(self: Tvi.Listener) ローカルの受信を終了します。複数回呼べます。

---@class Tvi.NetApi
---@field listen_local fun(port: integer, on_line: fun(line: string): boolean?): Tvi.Listener?, string? IPv4ループバックで1行ずつ受信します。失敗時は nil, err を返します。

---@class Tvi.ProjectRootOptions
---@field root_markers? string[] 探すマーカー名の配列。既定は { ".git" } です。

---@class Tvi.Link
---@field id integer リンクを列挙したときのID。自動再読み込み後は取り直してください。
---@field label string リンクの表示文字列。
---@field target string リンク先の文字列。

---@class Tvi.Document: userdata
---@field type fun(self: Tvi.Document): Tvi.DocumentType 表示形式を返します。
---@field path fun(self: Tvi.Document): string?, string? 文書のUTF-8絶対パス、または nil, err を返します。
---@field project_root fun(self: Tvi.Document, opts?: Tvi.ProjectRootOptions): string?, string? プロジェクトルートの絶対パス、または nil, err を返します。

---@class Tvi.VcsDiffError
---@field kind "base_path_missing"|"comparison_failed" 比較失敗の種類。
---@field message string 比較失敗の理由。

---@class Tvi.VcsDiffOptions
---@field on_complete? fun(count: integer?, err: Tvi.VcsDiffError?) 最初の有効な結果を反映してから一度だけ呼び出します。

---@class Tvi.MarkdownDocument: Tvi.Document
---@field type fun(self: Tvi.MarkdownDocument): "md" 表示形式を返します。
---@field links fun(self: Tvi.MarkdownDocument): Tvi.Link[] 対象のリンクを出現順に返します。
---@field resolve_link fun(self: Tvi.MarkdownDocument, id: integer): string?, string? リンク先の絶対パス、または nil, err を返します。存在は確認しません。
---@field scroll_to_line fun(self: Tvi.MarkdownDocument, line: integer) 元ファイルの1始まりの行へスクロールし、選べる文字があればカーソルも移します。
---@field open_vcs_diff fun(self: Tvi.MarkdownDocument, opts?: Tvi.VcsDiffOptions): boolean, string? 新規受付は true, nil、重複は false, nil、即時拒否は false, err。
---@field close_vcs_diff fun(self: Tvi.MarkdownDocument) 差分表示を閉じるか、準備中の要求を取り消します。
---@field next_diff fun(self: Tvi.MarkdownDocument): boolean 次の変更箇所を選んだ場合だけ true。
---@field prev_diff fun(self: Tvi.MarkdownDocument): boolean 前の変更箇所を選んだ場合だけ true。

---@class Tvi.PdfDocument: Tvi.Document
---@field type fun(self: Tvi.PdfDocument): "pdf" 表示形式を返します。
---@field zoom fun(self: Tvi.PdfDocument): number 表示中の倍率を返します。1.0は本文幅に合わせます。
---@field set_zoom fun(self: Tvi.PdfDocument, scale: number): boolean, string? 倍率変更を要求し、受付時は true, nil、拒否時は false, err を返します。
---@field pan_x fun(self: Tvi.PdfDocument, columns: integer) 表示を指定列数だけ横に移動します。正は右、負は左で、ページの端で止まります。

---@class Tvi.View: userdata
---@field cursor_position fun(self: Tvi.View): Tvi.CursorPosition? 本文カーソルの画面位置を返します。非表示ならnilです。
---@field leave_visual fun(self: Tvi.View): boolean カーソルを維持して選択を解除します。解除した場合だけ true。フロートは閉じません。
---@field document fun(self: Tvi.View): Tvi.MarkdownDocument|Tvi.PdfDocument|nil 表示中の文書を返します。文書を開き直したり、履歴から戻ったりした場合は取り直してください。
---@field open_file fun(self: Tvi.View, path: string): boolean, string?, boolean? 絶対パスを開きます。PDFの読み込みを開始した場合は true, nil, true を返します.
---@field open_float fun(self: Tvi.View, opts: Tvi.OpenFloatOptions): Tvi.Float フロートを開きます。すでに開いている場合は Lua エラーになります。

---@class Tvi.FloatDisplayOptions
---@field title? string 枠に表示するタイトル。
---@field header? string スクロールしても残る1行。
---@field lines? string[] 本文の行。更新時に指定すると本文全体を置き換えます。
---@field focus_line? integer|false 強調する1始まりの行番号。false で強調を解除します。

---@class Tvi.OpenFloatOptions: Tvi.FloatDisplayOptions
---@field on_key? fun(float: Tvi.Float, key: Tvi.FloatKey) キー入力を受け取るコールバック。

---@class Tvi.FloatKey
---@field name string キー名（例: "Enter"、"C-n"）。
---@field text? string 文字入力に対応する文字列。

---@class Tvi.Float: userdata
---@field update fun(self: Tvi.Float, opts: Tvi.FloatDisplayOptions) 指定した表示項目だけを更新します。
---@field close fun(self: Tvi.Float) フロートを閉じます。

---@class Tvi.ProcessOptions
---@field args? string[] コマンドに渡す引数。
---@field cwd? string 子プロセスの作業ディレクトリ。

---@class Tvi.ProcessResult
---@field stdout string NULを含む標準出力。標準エラーは含みません。
---@field ok boolean 終了成功時に true。
---@field code? integer 終了コード。取得できない場合は nil。

---@alias Tvi.ProcessErrorKind
---| "not_found" # 実行ファイルが見つかりません。
---| "cwd" # 作業ディレクトリを利用できません。
---| "spawn" # その他の実行エラーです。

---@class Tvi.ProcessError
---@field kind Tvi.ProcessErrorKind エラーの種類。
---@field message string エラーの理由。

---@class Tvi.ChildError
---@field kind "stdin"|"stdout"|"stderr"|"wait" 非同期エラーの種類。
---@field message string エラーの理由。

---@class Tvi.ChildExit
---@field ok boolean 終了成功時だけ true。終了要求を処理した場合は false。
---@field code? integer 取得できる場合の終了コード。
---@field terminated boolean 管理側が終了要求を処理した場合は true。

---@class Tvi.SpawnOptions: Tvi.ProcessOptions
---@field on_stdout? fun(bytes: string) 標準出力のバイト列断片。
---@field on_stderr? fun(bytes: string) 標準エラーのバイト列断片。
---@field on_error? fun(err: Tvi.ChildError) 非同期エラー。
---@field on_exit? fun(result: Tvi.ChildExit) 出力後に1回だけ呼ぶ終了通知。

---@class Tvi.Child: userdata
---@field write fun(self: Tvi.Child, data: string): boolean, string? バイト列全体をキューに受け付けるか、何も受け付けず拒否します。
---@field close_stdin fun(self: Tvi.Child) 未完了の書き込み後にEOFを渡します。
---@field terminate fun(self: Tvi.Child) 終了を要求します。繰り返し呼べます。

---@class Tvi.ProcessApi
---@field run fun(program: string, opts: Tvi.ProcessOptions): Tvi.ProcessResult?, Tvi.ProcessError? シェルを介さず同期実行します。実行できない場合は nil, err を返します。
---@field spawn fun(program: string, opts?: Tvi.SpawnOptions): Tvi.Child?, Tvi.ProcessError? シェルを介さず管理子を起動します。起動できない場合は nil, err を返します。

---@class Tvi.JsonApi
---@field null lightuserdata JSONのnullを表す値。
---@field encode fun(value: any): string 1個のJSON値を返します。末尾の改行はありません。
---@field decode fun(text: string): any 1個のJSON値をLua値にします。不正な入力はLuaエラーです。

---@alias Tvi.StyleGroup
---| "document.normal"
---| "markdown.heading1"
---| "markdown.heading2"
---| "markdown.heading3"
---| "markdown.heading4"
---| "markdown.heading5"
---| "markdown.heading6"
---| "markdown.link"
---| "markdown.quote"
---| "markdown.code"
---| "search.match"
---| "search.current"
---| "ui.status"
---| "ui.prompt"
---| "float.normal"
---| "float.border"

---@alias Tvi.Color
---| "default"
---| "black"
---| "red"
---| "green"
---| "yellow"
---| "blue"
---| "magenta"
---| "cyan"
---| "white"
---| "bright_black"
---| "bright_red"
---| "bright_green"
---| "bright_yellow"
---| "bright_blue"
---| "bright_magenta"
---| "bright_cyan"
---| "bright_white"
---| string # #RRGGBB 形式の色も指定できます。

---@class Tvi.Style
---@field fg? Tvi.Color 文字色。
---@field bg? Tvi.Color 背景色。
---@field bold? boolean 太字。
---@field italic? boolean 斜体。
---@field underline? boolean 下線。
---@field reverse? boolean 反転。

---@class Tvi.ColorschemeApi
---@field set fun(styles: table<Tvi.StyleGroup, Tvi.Style>) 既定の配色を基準に全体を置き換えます。空テーブルで既定に戻ります。

---@class Tvi.Api
---@field keymap Tvi.KeymapApi
---@field command Tvi.CommandApi
---@field ui Tvi.UiApi
---@field net Tvi.NetApi
---@field process Tvi.ProcessApi
---@field json Tvi.JsonApi
---@field colorscheme Tvi.ColorschemeApi

-- 実際のグローバルは tvi 本体が作成します。
if false then
  ---@type Tvi.Api
  tvi = nil
end
