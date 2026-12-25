; Highlight rules for GraphQL. Later rules win.
(comment) @comment
(description) @comment

(field (name) @property)
(field_definition (name) @property)
(input_value_definition (name) @variable.parameter)
(object_field (name) @property)
(argument (name) @variable.parameter)
(variable) @variable
(enum_value) @constant
(fragment_name) @function
(operation_definition (name) @function)
(directive) @attribute
(directive_definition (name) @attribute)

(named_type (name) @type)
(object_type_definition (name) @type)
(interface_type_definition (name) @type)
(union_type_definition (name) @type)
(enum_type_definition (name) @type)
(scalar_type_definition (name) @type)
(input_object_type_definition (name) @type)

[
  "directive" "enum" "extend" "fragment" "implements" "input" "interface" "mutation"
  "on" "query" "repeatable" "scalar" "schema" "subscription" "type" "union"
] @keyword

(string_value) @string
[(int_value) (float_value)] @number
(boolean_value) @boolean
(null_value) @constant.builtin
