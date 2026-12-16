; Keywords
[
  "use"
  "module"
  "target"
  "type"
  "schema"
  "enum"
  "source"
  "query"
  "stream"
  "command"
  "invalidates"
  "port"
  "widget"
  "fallback"
  "provides"
  "normalizes"
  "store"
  "theme"
  "pack"
  "packs"
  "component"
  "property"
  "state"
  "signal"
  "event"
  "emit"
  "style"
  "fun"
  "render"
  "let"
  "when"
  "for"
  "of"
  "in"
  "key"
  "if"
  "else"
  "test"
  "provide"
  "send"
  "within"
  "expect"
  "expect_not"
] @keyword

; Built-in target predicates
[
  "form"
  "scheme"
  "supports"
  "width"
] @function.builtin

; Async query & command variants
[
  "Pending"
  "Stale"
  "Ready"
  "Failed"
  "Idle"
  "Running"
  "Succeeded"
] @constructor

; Types & tags
(type_identifier) @type
(element tag: (identifier) @tag)
(element tag: (type_identifier) @type)
(style_ref (identifier) @attribute)
(css_property) @property
(attribute name: (identifier) @attribute)

; Literals & comments
(string) @string
(number) @number
(boolean) @boolean
(comment) @comment
(interpolation "#{" @punctuation.special "}" @punctuation.special)
