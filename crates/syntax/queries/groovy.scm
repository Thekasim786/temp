; Highlight rules for Groovy and Gradle build scripts. Later rules win.
[(line_comment) (block_comment) (shebang)] @comment

(identifier) @variable
(field_access field: (identifier) @property)
(map_item key: (identifier) @property)
(formal_parameter name: (identifier) @variable.parameter)

[(type_identifier) (integral_type) (floating_point_type) (boolean_type) (void_type)] @type
(class_declaration name: (identifier) @type)
(interface_declaration name: (identifier) @type)
(enum_declaration name: (identifier) @type)
(constructor_declaration name: (identifier) @constructor)

(method_declaration name: (identifier) @function)
(function_definition name: (identifier) @function)
(method_invocation name: (identifier) @function)
; Gradle: implementation 'group:name:1.0'
(juxt_function_call name: (identifier) @function)

[(annotation) (marker_annotation)] @attribute

[
  "abstract" "as" "assert" "break" "case" "catch" "class" "continue" "def" "default"
  "do" "else" "enum" "extends" "final" "finally" "for" "if" "implements" "import" "in"
  "instanceof" "interface" "native" "new" "package" "private" "protected" "public"
  "return" "static" "strictfp" "switch" "synchronized" "throw" "throws" "transient"
  "try" "volatile" "while"
] @keyword

[(string_literal) (character_literal)] @string
(escape_sequence) @string.escape
(string_interpolation) @variable
[
  (decimal_integer_literal) (hex_integer_literal) (octal_integer_literal)
  (binary_integer_literal) (decimal_floating_point_literal)
  (hex_floating_point_literal)
] @number
[(true) (false)] @boolean
(null_literal) @constant.builtin
[(this) (super)] @variable.builtin
