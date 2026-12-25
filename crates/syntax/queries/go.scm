; Added after the Go grammar's own rules, which list identifiers last and so would
; color every function name as a variable (here, later rules win).
(call_expression function: (identifier) @function)
(call_expression
  function: (selector_expression field: (field_identifier) @function.method))
((call_expression function: (identifier) @function.builtin)
  (#match? @function.builtin
    "^(append|cap|clear|close|complex|copy|delete|imag|len|make|max|min|new|panic|print|println|real|recover)$"))
(function_declaration name: (identifier) @function)
(method_declaration name: (field_identifier) @function.method)
