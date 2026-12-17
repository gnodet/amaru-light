use super::from_wiki;

#[test]
fn turns_headings_into_markdown() {
    assert_eq!(from_wiki("h1. Title"), "# Title");
    assert_eq!(from_wiki("h2. Cause\nIt breaks."), "## Cause\nIt breaks.");
    assert_eq!(from_wiki("h6. Small"), "###### Small");
    assert_eq!(from_wiki("h7. Not one"), "h7. Not one");
    assert_eq!(from_wiki("the h2. here"), "the h2. here");
}

#[test]
fn turns_code_blocks_into_fences_without_touching_their_content() {
    let wiki = "Run:\n{code:java}\nint *a* = b_c_d; // h2. no\n# not a list\n{code}\nDone.";
    assert_eq!(
        from_wiki(wiki),
        "Run:\n```java\nint *a* = b_c_d; // h2. no\n# not a list\n```\nDone."
    );
    assert_eq!(
        from_wiki("{noformat}\n|a|b|\n  [x|http://y]\n{noformat}"),
        "```\n|a|b|\n  [x|http://y]\n```"
    );
    assert_eq!(
        from_wiki("{code:title=A.java|language=java}x{code}"),
        "A.java:\n```java\nx\n```"
    );
    assert_eq!(from_wiki("{code}\nx\n{code}"), "```\nx\n```");
}

#[test]
fn puts_a_code_block_inside_a_line_on_lines_of_its_own() {
    assert_eq!(
        from_wiki("See {code}a_b_{code} and *this*."),
        "See \n```\na_b_\n```\n and **this**."
    );
}

#[test]
fn runs_an_unclosed_code_block_to_the_end() {
    assert_eq!(from_wiki("{code}\n*a*"), "```\n*a*\n```");
}

#[test]
fn makes_a_fence_longer_than_the_backticks_inside() {
    assert_eq!(from_wiki("{noformat}\n```\n{noformat}"), "````\n```\n````");
}

#[test]
fn turns_inline_code_into_backticks() {
    assert_eq!(
        from_wiki("Set {{camel.main_name}} to *on*"),
        "Set `camel.main_name` to **on**"
    );
    assert_eq!(from_wiki("{{a`b}}"), "``a`b``");
}

#[test]
fn turns_text_effects_into_markdown() {
    assert_eq!(from_wiki("a *bold* word"), "a **bold** word");
    assert_eq!(from_wiki("an _italic_ word"), "an *italic* word");
    assert_eq!(from_wiki("a -struck- word"), "a ~~struck~~ word");
    assert_eq!(from_wiki("an +underlined+ word"), "an +underlined+ word");
    assert_eq!(from_wiki("(*bold*)."), "(**bold**).");
}

#[test]
fn leaves_marks_that_are_not_effects() {
    for text in [
        "snake_case_name",
        "a re-try-ing b",
        "mvn -Dquickly -DskipTests install",
        "2 * 3 * 4",
        "from -1 to -2",
        "already **bold**",
        "an \\*escaped\\* star",
    ] {
        assert_eq!(from_wiki(text), text);
    }
}

#[test]
fn turns_links_into_markdown() {
    assert_eq!(
        from_wiki("see [the docs|https://camel.apache.org/x_y-z/]"),
        "see [the docs](https://camel.apache.org/x_y-z/)"
    );
    assert_eq!(
        from_wiki("see [https://example.org/a_b_c]"),
        "see <https://example.org/a_b_c>"
    );
    assert_eq!(
        from_wiki("at https://example.org/a_b-c-d_ now"),
        "at https://example.org/a_b-c-d_ now"
    );
}

#[test]
fn leaves_other_links_alone() {
    for text in ["ping [~davsclaus]", "see [^log.txt]", "[#anchor]", "[x|y]"] {
        assert_eq!(from_wiki(text), text);
    }
}

#[test]
fn turns_lists_into_markdown() {
    assert_eq!(
        from_wiki("* one\n** one.a\n* two"),
        "- one\n  - one.a\n- two"
    );
    assert_eq!(
        from_wiki("# first\n## first.a\n# second"),
        "1. first\n   1. first.a\n1. second"
    );
    assert_eq!(from_wiki("#* mixed"), "   - mixed");
    assert_eq!(from_wiki("- dash *item*"), "- dash **item**");
}

#[test]
fn turns_quotes_into_markdown() {
    assert_eq!(
        from_wiki("{quote}\nSaid *this*.\n\nAnd that.\n{quote}\nThen."),
        "> Said **this**.\n>\n> And that.\n\nThen."
    );
    assert_eq!(from_wiki("{quote}one line{quote}"), "> one line");
    assert_eq!(from_wiki("bq. quoted\nnext"), "> quoted\n\nnext");
}

#[test]
fn turns_tables_into_markdown() {
    assert_eq!(
        from_wiki("||Name||Link||\n|a|[b|https://b.org]|\n|{{c|d}}|e|\nAfter."),
        "| Name | Link |\n| --- | --- |\n| a | [b](https://b.org) |\n| `c\\|d` | e |\n\nAfter."
    );
}

#[test]
fn gives_a_table_without_a_header_an_empty_one() {
    assert_eq!(
        from_wiki("|a|b|\n|c|d|"),
        "|  |  |\n| --- | --- |\n| a | b |\n| c | d |"
    );
}

#[test]
fn leaves_unrecognised_markup_as_it_is() {
    for text in [
        "{color:red}red{color}",
        "{panel:title=x}inside{panel}",
        "a line\\\\break",
        "----",
        "x^2^ and H~2~O",
        "an { alone and a [ too",
        "{code without close brace",
    ] {
        assert_eq!(from_wiki(text), text);
    }
}

#[test]
fn reads_windows_line_ends() {
    assert_eq!(from_wiki("h2. A\r\nb\r\n"), "## A\nb");
}

#[test]
fn leaves_markdown_text_readable() {
    assert_eq!(from_wiki(""), "");
    assert_eq!(
        from_wiki("Plain text.\n\nTwo lines."),
        "Plain text.\n\nTwo lines."
    );
}

#[test]
fn does_not_take_inline_code_naming_a_tag_for_a_block() {
    assert_eq!(
        from_wiki("Use {{code}} blocks here.\n\nh2. Next"),
        "Use `code` blocks here.\n\n## Next"
    );
    assert_eq!(
        from_wiki("Wrap it in {{{noformat}}} or {{{quote}}}."),
        "Wrap it in `{noformat}` or `{quote}`."
    );
}

#[test]
fn handles_quote_tags_anywhere_in_a_line() {
    assert_eq!(
        from_wiki("{quote}quoted{quote} my reply\nnext"),
        "> quoted\n\nmy reply\nnext"
    );
    assert_eq!(
        from_wiki("He said: {quote}\nquoted\n{quote}\nMy reply"),
        "He said:\n> quoted\n\nMy reply"
    );
    assert_eq!(from_wiki("a {quote}x{quote}"), "a\n> x");
}

#[test]
fn leaves_globs_alone() {
    for text in [
        "match **/*.java and **/*.xml files",
        "*.java and *.xml, or foo/*",
        "rm -rf target/* and */build",
    ] {
        assert_eq!(from_wiki(text), text);
    }
}

#[test]
fn applies_effects_around_inline_code_and_links() {
    assert_eq!(from_wiki("*Use {{x}} here*"), "**Use `x` here**");
    assert_eq!(
        from_wiki("_see [docs|https://a.org/x_y]_"),
        "*see [docs](https://a.org/x_y)*"
    );
}

#[test]
fn keeps_the_title_of_a_code_block() {
    assert_eq!(
        from_wiki("{code:title=Route.java|borderStyle=solid}\nfrom(a);\n{code}"),
        "Route.java:\n```\nfrom(a);\n```"
    );
    assert_eq!(
        from_wiki("{code:xml|title=pom.xml}\n<a/>\n{code}"),
        "pom.xml:\n```xml\n<a/>\n```"
    );
}

#[test]
fn turns_braced_effects_into_markdown() {
    assert_eq!(from_wiki("{*}bold{*} and {_}it{_}"), "**bold** and *it*");
    assert_eq!(from_wiki("Camel{*}Context{*}"), "Camel**Context**");
    assert_eq!(from_wiki("a {*} alone"), "a {*} alone");
}

#[test]
fn keeps_markdown_code_fences_and_their_content() {
    let md = "Run:\n```sh\n# build the module\n* not a list {{x}}\n```\nh2. After";
    assert_eq!(
        from_wiki(md),
        "Run:\n```sh\n# build the module\n* not a list {{x}}\n```\n## After"
    );
    assert_eq!(from_wiki("~~~~\n```\n*a*\n~~~~"), "~~~~\n```\n*a*\n~~~~");
    assert_eq!(from_wiki("```\nh1. open"), "```\nh1. open");
    assert_eq!(from_wiki("a ```b``` c"), "a ```b``` c");
}

#[test]
fn keeps_a_markdown_table_with_its_header() {
    assert_eq!(
        from_wiki("| a | *b* |\n|---|:-:|\n| c | d |"),
        "| a | **b** |\n|---|:-:|\n| c | d |"
    );
}

#[test]
fn reads_code_parameters_on_the_tag_line_only() {
    assert_eq!(
        from_wiki("Use {code:x=\nhidden one\nhidden two} after"),
        "Use {code:x=\nhidden one\nhidden two} after"
    );
}
