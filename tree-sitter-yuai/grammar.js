/// Tree-sitter grammar for Yuai (.yuai)
module.exports = grammar({
  name: "yuai",

  extras: ($) => [/\s/, $.comment],

  rules: {
    source_file: ($) =>
      repeat(
        choice(
          $.use_declaration,
          $.module_declaration,
          $.target_declaration,
          $.type_declaration,
          $.schema_declaration,
          $.enum_declaration,
          $.signal_declaration,
          $.fun_declaration,
          $.widget_declaration,
          $.port_declaration,
          $.store_declaration,
          $.theme_declaration,
          $.source_declaration,
          $.component_declaration,
          $.test_declaration,
        ),
      ),

    comment: ($) => token(seq("//", /.*/)),

    module_declaration: ($) =>
      seq(
        "module",
        field("name", $.identifier),
        "{",
        repeat(
          choice(
            $.use_declaration,
            $.module_declaration,
            $.target_declaration,
            $.type_declaration,
            $.schema_declaration,
            $.enum_declaration,
            $.signal_declaration,
            $.fun_declaration,
            $.widget_declaration,
            $.port_declaration,
            $.store_declaration,
            $.theme_declaration,
            $.source_declaration,
            $.component_declaration,
            $.test_declaration,
          ),
        ),
        "}",
      ),

    type_declaration: ($) =>
      choice(
        seq("type", field("name", $.type_identifier), "{", repeat($.field_declaration), "}"),
        seq(
          "type",
          field("name", $.type_identifier),
          "=",
          optional("|"),
          $.union_variant,
          repeat(seq("|", $.union_variant)),
        ),
      ),

    union_variant: ($) =>
      seq(field("name", $.type_identifier), optional($.param_list)),

    enum_declaration: ($) =>
      seq("enum", field("name", $.type_identifier), "{", commaSep($.type_identifier), "}"),

    fun_declaration: ($) =>
      seq(
        "fun",
        field("name", $.identifier),
        optional($.param_list),
        optional(seq(":", $.type_expr)),
        "{",
        repeat(seq(choice($.let_statement, $.assignment, $.expression), optional(";"))),
        "}",
      ),

    let_statement: ($) => seq("let", field("name", $.identifier), "=", $.expression),

    widget_declaration: ($) =>
      seq(
        "widget",
        field("name", $.type_identifier),
        "{",
        repeat(
          choice(
            $.property_declaration,
            $.event_declaration,
            seq("fallback", "{", repeat($.ui_node), "}"),
          ),
        ),
        "}",
      ),

    port_declaration: ($) =>
      seq("port", field("name", $.identifier), "{", repeat(/[^}]+/), "}"),

    store_declaration: ($) =>
      seq("store", field("name", $.type_identifier), "{", repeat(choice($.signal_declaration, $.state_declaration, $.fun_declaration)), "}"),

    theme_declaration: ($) =>
      seq("theme", field("name", $.identifier), "{", repeat(/[^}]+/), "}"),

    event_declaration: ($) =>
      seq("event", field("name", $.identifier), optional($.param_list), optional(";")),

    signal_declaration: ($) =>
      seq(
        "signal",
        field("name", $.identifier),
        optional(seq(":", $.type_expr)),
        optional(seq(choice("=", "=>"), $.expression)),
        optional(";"),
      ),

    test_declaration: ($) =>
      seq("test", field("name", $.string), "{", repeat(/[^}]+/), "}"),

    use_declaration: ($) =>
      seq(
        "use",
        repeat(seq($.identifier, "::")),
        choice(
          "*",
          seq("{", commaSep(choice($.type_identifier, $.identifier)), "}"),
          choice($.type_identifier, $.identifier),
        ),
        optional(";"),
      ),

    target_declaration: ($) =>
      seq("target", field("name", $.identifier), "=", $.target_predicate, optional(";")),

    target_predicate: ($) =>
      choice(
        prec.left(1, seq($.target_predicate, "||", $.target_predicate)),
        prec.left(2, seq($.target_predicate, "&&", $.target_predicate)),
        prec(3, seq("!", $.target_predicate)),
        seq("(", $.target_predicate, ")"),
        "_",
        seq(choice("port", "form", "scheme", "supports"), "(", $.identifier, ")"),
        seq("width", choice("<", ">="), $.number, optional("px")),
        $.identifier,
      ),

    schema_declaration: ($) =>
      seq("schema", field("name", $.type_identifier), "{", repeat($.schema_field), "}"),

    schema_field: ($) =>
      seq(field("name", $.identifier), ":", field("type", $.type_expr), optional(choice(",", ";"))),

    source_declaration: ($) =>
      seq("source", field("name", $.type_identifier), "{", repeat($.source_member), "}"),

    source_member: ($) =>
      choice(
        seq(
          choice("query", "stream"),
          field("name", $.identifier),
          $.param_list,
          ":",
          field("return_type", $.type_expr),
          optional(";"),
        ),
        seq(
          "command",
          field("name", $.identifier),
          $.param_list,
          optional(seq(":", field("return_type", $.type_expr))),
          optional(seq("invalidates", "[", commaSep($.identifier), "]")),
          optional(";"),
        ),
      ),

    component_declaration: ($) =>
      seq("component", field("name", $.type_identifier), "{", repeat($.component_member), "}"),

    component_member: ($) =>
      choice(
        $.property_declaration,
        $.state_declaration,
        $.signal_declaration,
        $.event_declaration,
        $.style_declaration,
        $.render_function,
        $.fun_declaration,
        $.test_declaration,
      ),

    property_declaration: ($) =>
      seq(
        "property",
        field("name", $.identifier),
        optional(seq(":", $.type_expr)),
        optional(seq("=", $.expression)),
        optional(";"),
      ),

    state_declaration: ($) =>
      seq(
        "state",
        field("name", $.identifier),
        optional(seq(":", $.type_expr)),
        optional(seq("=", $.expression)),
        optional(";"),
      ),

    style_declaration: ($) =>
      seq(
        "style",
        field("name", $.identifier),
        optional($.param_list),
        "{",
        repeat(choice($.style_when_target, $.style_property)),
        "}",
      ),

    style_when_target: ($) =>
      seq(
        "when",
        "target",
        "{",
        repeat(seq($.target_predicate, "=>", "{", repeat($.style_property), "}")),
        "}",
      ),

    style_property: ($) =>
      seq(field("name", $.css_property), ":", field("value", /[^;{}]+/), optional(";")),

    render_function: ($) =>
      seq(optional("fun"), "render", optional(seq("(", ")")), "{", repeat($.ui_node), "}"),

    ui_node: ($) =>
      choice(
        $.element,
        $.when_block,
        $.for_block,
        $.if_block,
        $.expr_block,
        $.string,
      ),

    element: ($) =>
      choice(
        seq(
          "<",
          field("tag", choice($.type_identifier, $.identifier)),
          optional($.style_ref),
          repeat($.attribute),
          "/>",
        ),
        seq(
          "<",
          field("tag", choice($.type_identifier, $.identifier)),
          optional($.style_ref),
          repeat($.attribute),
          ">",
          repeat($.ui_node),
          "</",
          choice($.type_identifier, $.identifier),
          ">",
        ),
      ),

    style_ref: ($) =>
      seq("::", $.identifier, optional(seq("(", commaSep($.expression), ")"))),

    attribute: ($) =>
      seq(
        field("name", $.identifier),
        "=",
        choice($.string, seq("{", choice($.event_handler, $.expression), "}")),
      ),

    event_handler: ($) =>
      choice(
        seq($.identifier, "=>", choice($.assignment, $.expression)),
        $.assignment,
      ),

    assignment: ($) => seq($.identifier, "=", $.expression),

    when_block: ($) =>
      seq(
        "{",
        "when",
        choice(
          seq("target", "{", repeat(seq($.target_predicate, "=>", $.ui_node)), "}"),
          seq(
            $.type_identifier,
            ".",
            $.identifier,
            $.named_arg_list,
            "{",
            repeat(
              seq(
                choice("Pending", "Stale", "Ready", "Failed"),
                optional(seq("(", $.identifier, ")")),
                "=>",
                $.ui_node,
              ),
            ),
            "}",
          ),
        ),
        "}",
      ),

    for_block: ($) =>
      seq(
        "{",
        "for",
        $.identifier,
        choice("of", "in"),
        $.expression,
        optional(seq("key", $.expression)),
        "{",
        repeat($.ui_node),
        "}",
        "}",
      ),

    if_block: ($) =>
      seq(
        "{",
        "if",
        $.expression,
        "{",
        repeat($.ui_node),
        "}",
        optional(seq("else", "{", repeat($.ui_node), "}")),
        "}",
      ),

    expr_block: ($) => seq("{", $.expression, "}"),

    param_list: ($) => seq("(", commaSep($.param), ")"),
    param: ($) => seq($.identifier, ":", $.type_expr, optional(seq("=", $.expression))),
    named_arg_list: ($) => seq("(", commaSep(seq($.identifier, ":", $.expression)), ")"),

    type_expr: ($) =>
      choice(
        seq($.type_identifier, "(", commaSep($.type_expr), ")"),
        $.type_identifier,
      ),

    expression: ($) =>
      choice(
        prec.right(1, seq($.expression, "?", $.expression, ":", $.expression)),
        prec.left(2, seq($.expression, choice("||", "&&", "==", "!=", "+", "-"), $.expression)),
        prec(3, seq("!", $.expression)),
        prec.left(4, seq($.expression, ".", $.identifier)),
        seq($.type_identifier, ".", $.identifier, $.named_arg_list),
        seq("(", $.expression, ")"),
        $.string,
        $.number,
        $.boolean,
        "null",
        $.identifier,
      ),

    string: ($) =>
      seq('"', repeat(choice($.interpolation, /[^"\\#]+/, /\\./, "#")), '"'),
    interpolation: ($) => seq("#{", $.expression, "}"),
    boolean: ($) => choice("true", "false"),
    number: ($) => /-?\d+(\.\d+)?/,
    type_identifier: ($) => /[A-Z][A-Za-z0-9_]*/,
    identifier: ($) => /[a-z_][A-Za-z0-9_-]*/,
    css_property: ($) => /[a-z][a-z0-9-]*/,
  },
});

function commaSep(rule) {
  return optional(seq(rule, repeat(seq(",", rule)), optional(",")));
}
