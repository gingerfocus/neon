; Use the editor's Markdown styles for LaTeX markup. The grammar knows common
; commands by name; any other is a command_name.
(begin command: _ @keyword)
(end command: _ @keyword)
(_ command: _ @function)
(command_name) @function
(begin name: (curly_group_text (text) @property))
(end name: (curly_group_text (text) @property))
(title_declaration text: (curly_group (_) @title))
(part text: (curly_group (_) @title))
(chapter text: (curly_group (_) @title))
(section text: (curly_group (_) @title))
(subsection text: (curly_group (_) @title))
(subsubsection text: (curly_group (_) @title))
(paragraph text: (curly_group (_) @title))
(subparagraph text: (curly_group (_) @title))
(label) @link_text
(citation keys: (curly_group_text_list (text) @link_text))
[(path) (uri)] @link_uri
["\\item" "\\item*"] @punctuation.list_marker

[(line_comment) (block_comment) (comment_environment)] @comment
["$" "$$" "\\(" "\\)" "\\[" "\\]"] @punctuation.special
["{" "}"] @punctuation.bracket
["^" "_"] @operator
