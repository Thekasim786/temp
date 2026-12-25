; Highlight rules for HCL (Terraform). Later rules win.
(comment) @comment

(variable_expr (identifier) @variable)
(get_attr (identifier) @property)
(attribute (identifier) @property)
(object_elem key: (expression (variable_expr (identifier) @property)))
(function_call (identifier) @function)

; resource "aws_instance" "web" { ... }: the kind of block, then its labels.
(block (identifier) @type)
(block . (identifier) @keyword)

["for" "in" "if" "else" "endfor" "endif"] @keyword

[
  (string_lit)
  (quoted_template_start)
  (quoted_template_end)
  (template_literal)
  (heredoc_start)
  (heredoc_identifier)
] @string
[(template_interpolation_start) (template_interpolation_end)] @punctuation.special
[(template_directive_start) (template_directive_end)] @punctuation.special

(numeric_lit) @number
(bool_lit) @boolean
(null_lit) @constant.builtin
