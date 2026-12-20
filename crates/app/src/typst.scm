; Use the editor's Markdown styles for Typst markup.
(heading) @title
(heading_marker) @punctuation.special
(strong) @emphasis.strong
(emph) @emphasis
(term) @emphasis.strong
[(list_marker) (enum_marker) (term_marker)] @punctuation.list_marker
(raw_span) @text.code.span
(raw_block) @text.literal
(raw_lang) @label
(url) @link_uri
(reference) @link_text
(label) @label
[(escape) (linebreak)] @string.escape

; Code and math
[(line_comment) (block_comment)] @comment
["#" "$" (align_point)] @punctuation.special
["(" ")" "[" "]" "{" "}" (math_delimiter)] @punctuation.bracket
["," ";" "." ":"] @punctuation.delimiter
[
  "let" "set" "show" "context" "if" "else" "for" "while"
  (break_statement) (continue_statement) "return" "import" "include" "as"
  "and" "or" "not" "in"
] @keyword
[
  "+" "-" "−" "*" "/" "==" "!=" "<" "<=" ">" ">=" "="
  "+=" "-=" "−=" "*=" "/=" "=>" ".."
  (math_shorthand) (math_symbol) (primes) (root_sign)
] @operator
(math_attach ["_" "^"] @operator)
(string) @string
[(int) (float) (numeric) (math_number)] @number
[(bool) (none) (auto)] @constant
[(identifier) (math_letter) (math_ident)] @variable
(named name: (identifier) @property)
(let_binding name: (identifier) @function)
(call function: (identifier) @function)
(call function: (field_access field: (identifier) @function))
(set_rule target: (identifier) @function)
(show_rule selector: (identifier) @function)
(math_call function: (math_ident) @function)
