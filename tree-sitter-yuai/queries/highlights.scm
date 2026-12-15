; Keywords
[
  "import"
  "from"
  "target"
  "schema"
  "source"
  "query"
  "stream"
  "command"
  "invalidates"
  "component"
  "property"
  "state"
  "style"
  "fun"
  "render"
  "when"
  "for"
  "of"
  "in"
  "key"
  "if"
  "else"
] @keyword

; Built-in target predicates
[
  "port"
  "form"
  "scheme"
  "supports"
  "width"
] @function.builtin

; Async query variants
[
  "Pending"
  "Stale"
  "Ready"
  "Failed"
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
