//! Les exemples du guide d'Emmet (https://docs.emmet.io/cheat-sheet/ et « Abbreviations »).

use super::*;

/// Le texte déployé, champs à leur valeur par défaut, indentation par deux espaces.
fn html(abbr: &str) -> String {
    preview(&expand(abbr, Syntax::Html).unwrap_or_else(|| panic!("{abbr} : pas d'expansion")), "  ")
}

fn jsx(abbr: &str) -> String {
    preview(&expand(abbr, Syntax::Jsx).unwrap(), "  ")
}

fn css(abbr: &str) -> String {
    preview(&expand(abbr, Syntax::Css).unwrap_or_else(|| panic!("{abbr} : pas d'expansion")), "  ")
}

#[test]
fn child_sibling_climb() {
    assert_eq!(html("nav>ul>li"), "<nav>\n  <ul>\n    <li></li>\n  </ul>\n</nav>");
    assert_eq!(html("div+p+bq"), "<div></div>\n<p></p>\n<blockquote></blockquote>");
    assert_eq!(html("div+div>p>span+em^bq"), "<div></div>\n<div>\n  <p><span></span><em></em></p>\n  <blockquote></blockquote>\n</div>");
    assert_eq!(html("div+div>p>span+em^^bq"), "<div></div>\n<div>\n  <p><span></span><em></em></p>\n</div>\n<blockquote></blockquote>");
}

#[test]
fn groups() {
    assert_eq!(
        html("div>(header>ul>li*2>a)+footer>p"),
        "<div>\n  <header>\n    <ul>\n      <li><a href=\"\"></a></li>\n      <li><a href=\"\"></a></li>\n    </ul>\n  </header>\n  <footer>\n    <p></p>\n  </footer>\n</div>"
    );
    assert_eq!(html("(div>dl>(dt+dd)*2)+footer>p"), "<div>\n  <dl>\n    <dt></dt>\n    <dd></dd>\n    <dt></dt>\n    <dd></dd>\n  </dl>\n</div>\n<footer>\n  <p></p>\n</footer>");
}

#[test]
fn multiplication_and_numbering() {
    assert_eq!(html("ul>li*5"), format!("<ul>\n{}</ul>", "  <li></li>\n".repeat(5)));
    assert_eq!(html("ul>li.item$*3"), "<ul>\n  <li class=\"item1\"></li>\n  <li class=\"item2\"></li>\n  <li class=\"item3\"></li>\n</ul>");
    assert_eq!(html("h$[title=item$]{Header $}*3"), "<h1 title=\"item1\">Header 1</h1>\n<h2 title=\"item2\">Header 2</h2>\n<h3 title=\"item3\">Header 3</h3>");
    assert_eq!(html("ul>li.item$$$*2"), "<ul>\n  <li class=\"item001\"></li>\n  <li class=\"item002\"></li>\n</ul>");
    assert_eq!(html("ul>li.item$@-*3"), "<ul>\n  <li class=\"item3\"></li>\n  <li class=\"item2\"></li>\n  <li class=\"item1\"></li>\n</ul>");
    assert_eq!(html("ul>li.item$@3*3"), "<ul>\n  <li class=\"item3\"></li>\n  <li class=\"item4\"></li>\n  <li class=\"item5\"></li>\n</ul>");
    assert_eq!(html("ul>li.item$@-3*3"), "<ul>\n  <li class=\"item5\"></li>\n  <li class=\"item4\"></li>\n  <li class=\"item3\"></li>\n</ul>");
    assert_eq!(html("p{\\$5}"), "<p>$5</p>");
}

#[test]
fn id_class_attributes_text() {
    assert_eq!(html("div#header+div.page+div#footer.class1.class2.class3"), "<div id=\"header\"></div>\n<div class=\"page\"></div>\n<div id=\"footer\" class=\"class1 class2 class3\"></div>");
    assert_eq!(html("td[title=\"Hello world!\" colspan=3]"), "<td title=\"Hello world!\" colspan=\"3\"></td>");
    assert_eq!(html("a{Click me}"), "<a href=\"\">Click me</a>");
    assert_eq!(html("p>{Click }+a{here}+{ to continue}"), "<p>Click <a href=\"\">here</a> to continue</p>");
    assert_eq!(html("p{Click }+a{here}"), "<p>Click </p>\n<a href=\"\">here</a>");
    assert_eq!(html("input[disabled.]"), "<input type=\"text\" disabled>");
}

#[test]
fn implicit_tags() {
    assert_eq!(html(".class"), "<div class=\"class\"></div>");
    assert_eq!(html("em>.class"), "<em><span class=\"class\"></span></em>");
    assert_eq!(html("ul>.class"), "<ul>\n  <li class=\"class\"></li>\n</ul>");
    assert_eq!(html("table>.row>.col"), "<table>\n  <tr class=\"row\">\n    <td class=\"col\"></td>\n  </tr>\n</table>");
    assert_eq!(html("select>.o"), "<select name=\"\" id=\"\">\n  <option class=\"o\"></option>\n</select>");
}

#[test]
fn void_and_self_closing() {
    assert_eq!(html("br"), "<br>");
    assert_eq!(html("img"), "<img src=\"\" alt=\"\">");
    assert_eq!(html("my-el/"), "<my-el>");
    assert_eq!(jsx("img"), "<img src=\"\" alt=\"\" />");
}

#[test]
fn aliases() {
    assert_eq!(html("a:link"), "<a href=\"http://\"></a>");
    assert_eq!(html("link:css"), "<link rel=\"stylesheet\" href=\"style.css\">");
    assert_eq!(html("input:t"), "<input type=\"text\" name=\"\" id=\"\">");
    assert_eq!(html("btn:s"), "<button type=\"submit\"></button>");
    assert_eq!(html("bq"), "<blockquote></blockquote>");
    assert_eq!(html("c"), "<!--  -->");
}

#[test]
fn html5_skeleton() {
    let out = html("!");
    assert_eq!(
        out,
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n  <meta charset=\"UTF-8\">\n  <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n  <title>Document</title>\n</head>\n<body>\n  \n</body>\n</html>"
    );
    // Les champs : la largeur, l'échelle, le titre, le corps.
    let t = expand("!", Syntax::Html).unwrap();
    assert!(t.body.contains("<title>$F"), "{}", t.body);
    assert!(t.body.ends_with("$END$"));
}

#[test]
fn lorem() {
    let p = html("p>lorem5");
    assert!(p.starts_with("<p>Lorem ipsum dolor"), "{p}");
    assert!(p.ends_with(".</p>"));
    assert_eq!(p.split_whitespace().count(), 5);
    let words = html("lorem").split_whitespace().count();
    assert_eq!(words, 30);
    let list = html("ul>li*3>lorem4");
    let lines: Vec<&str> = list.lines().collect();
    assert_eq!(lines.len(), 5);
    assert_ne!(lines[1], lines[2]);
}

#[test]
fn jsx_attributes() {
    assert_eq!(jsx("div.a>label[for=x]"), "<div className=\"a\"><label htmlFor=\"x\"></label></div>");
    assert_eq!(jsx("ul>li.x"), "<ul>\n  <li className=\"x\"></li>\n</ul>");
    assert_eq!(jsx("button[onClick={go}]"), "<button onClick={go}></button>");
}

#[test]
fn tab_stops() {
    // Un seul arrêt vide : la place du curseur.
    let t = expand("div", Syntax::Html).unwrap();
    assert_eq!(t.body, "<div>$END$</div>");
    // Plusieurs : champs dans l'ordre (attributs vides, contenus vides), puis la fin.
    let t = expand("a+img", Syntax::Html).unwrap();
    let e = templates::expand_template(&t, "", "  ", None);
    assert_eq!(e.text, "<a href=\"\"></a><img src=\"\" alt=\"\">");
    assert_eq!(e.fields.len(), 4);
    assert_eq!(e.fields[0], vec![9..9]);
    assert_eq!(e.end, Some(e.text.chars().count()));
    // Même numéro dans un alias : un seul champ, plusieurs curseurs.
    let t = expand("inp", Syntax::Html).unwrap();
    let e = templates::expand_template(&t, "", "  ", None);
    assert_eq!(e.text, "<input type=\"text\" name=\"\" id=\"\">");
    assert_eq!(e.fields.iter().map(Vec::len).collect::<Vec<_>>(), vec![1, 2]);
}

#[test]
fn indentation_follows_the_line() {
    let t = expand("ul>li*2", Syntax::Html).unwrap();
    let e = templates::expand_template(&t, "    ", "\t", None);
    assert_eq!(e.text, "<ul>\n    \t<li></li>\n    \t<li></li>\n    </ul>");
}

#[test]
fn invalid_abbreviations() {
    for a in ["", "ul>", "div[", "(a", "p{x", "a*", ">p", "a)"] {
        assert!(expand(a, Syntax::Html).is_none(), "{a}");
    }
    // Un simple mot ne se déploie que s'il est une balise ou un alias.
    assert!(expandable("hello", Syntax::Html).is_none());
    assert!(expandable("div", Syntax::Html).is_some());
    assert!(expandable("foo>bar", Syntax::Html).is_some());
    assert!(expandable("lorem10", Syntax::Html).is_some());
    assert!(expandable("123", Syntax::Html).is_none());
}

#[test]
fn css_abbreviations() {
    assert_eq!(css("m10"), "margin: 10px;");
    assert_eq!(css("m10-20"), "margin: 10px 20px;");
    assert_eq!(css("m-10"), "margin: -10px;");
    assert_eq!(css("m10--20"), "margin: 10px -20px;");
    assert_eq!(css("p0"), "padding: 0;");
    assert_eq!(css("w100p"), "width: 100%;");
    assert_eq!(css("h100vh"), "height: 100vh;");
    assert_eq!(css("m1.5"), "margin: 1.5em;");
    assert_eq!(css("m2e"), "margin: 2em;");
    assert_eq!(css("lh1.5"), "line-height: 1.5;");
    assert_eq!(css("z10"), "z-index: 10;");
    assert_eq!(css("df"), "display: flex;");
    assert_eq!(css("dib"), "display: inline-block;");
    assert_eq!(css("dn"), "display: none;");
    assert_eq!(css("d:f"), "display: flex;");
    assert_eq!(css("posa"), "position: absolute;");
    assert_eq!(css("tac"), "text-align: center;");
    assert_eq!(css("fwb"), "font-weight: bold;");
    assert_eq!(css("jcsb"), "justify-content: space-between;");
    assert_eq!(css("aic"), "align-items: center;");
    assert_eq!(css("ovh"), "overflow: hidden;");
    assert_eq!(css("ma"), "margin: auto;");
    assert_eq!(css("c#f"), "color: #fff;");
    assert_eq!(css("c#e0"), "color: #e0e0e0;");
    assert_eq!(css("bgc#fc0"), "background-color: #fc0;");
    assert_eq!(css("p10!"), "padding: 10px !important;");
    assert_eq!(css("m10+p5"), "margin: 10px;\npadding: 5px;");
    assert_eq!(css("d"), "display: block;");
    assert_eq!(css("bd"), "border: 1px solid #000;");
    assert_eq!(css("bg:n"), "background: none;");
    assert_eq!(css("fz12"), "font-size: 12px;");
    assert!(css("@m").starts_with("@media screen {"));
    assert!(expand("zzz10", Syntax::Css).is_none());
    // Sans valeur : le curseur à la place de la valeur.
    assert_eq!(expand("m", Syntax::Css).unwrap().body, "margin: $END$;");
}

#[test]
fn extraction() {
    fn at(line: &str) -> Option<&str> { extract(line, Syntax::Html).map(|i| &line[i..]) }
    assert_eq!(at("  ul>li*3"), Some("ul>li*3"));
    assert_eq!(at("<div>ul>li"), Some("ul>li"));
    assert_eq!(at("<p>text</p>div.x"), Some("div.x"));
    assert_eq!(at("<div class=\"a\">p"), Some("p"));
    assert_eq!(at("x a[title=\"a b\"]"), Some("a[title=\"a b\"]"));
    assert_eq!(at("p{Hello world}"), Some("p{Hello world}"));
    assert_eq!(at("return (div.a"), Some("div.a"));
    assert_eq!(at("(div>p)+ul"), Some("(div>p)+ul"));
    assert_eq!(at("<div"), None);
    assert_eq!(at("a[title"), None);
    fn c(line: &str) -> Option<&str> { extract(line, Syntax::Css).map(|i| &line[i..]) }
    assert_eq!(c("  m10"), Some("m10"));
    assert_eq!(c("a { df"), Some("df"));
    assert_eq!(c("  10px"), None);
}

#[test]
fn context() {
    assert_eq!(syntax_at(Host::Html, "<body>\n  "), Some(Syntax::Html));
    assert_eq!(syntax_at(Host::Html, "<div class=\"x"), None);
    assert_eq!(syntax_at(Host::Html, "<div cla"), None);
    assert_eq!(syntax_at(Host::Html, "<!-- a "), None);
    assert_eq!(syntax_at(Host::Html, "<style>\nbody { "), Some(Syntax::Css));
    assert_eq!(syntax_at(Host::Html, "<style>\n"), None);
    assert_eq!(syntax_at(Host::Html, "<script>\nlet a = "), None);
    assert_eq!(syntax_at(Host::Html, "<script></script>\n"), Some(Syntax::Html));
    assert_eq!(syntax_at(Host::Php, "<?php\n$a = 1;\n"), None);
    assert_eq!(syntax_at(Host::Php, "<?php $a = 1; ?>\n<div>"), Some(Syntax::Html));
    assert_eq!(syntax_at(Host::Php, "<p><?= $x ?></p>"), Some(Syntax::Html));
    assert_eq!(syntax_at(Host::Html, "{{ user."), None);
    assert_eq!(syntax_at(Host::Html, "{% if a %}"), Some(Syntax::Html));
    assert_eq!(syntax_at(Host::Css, "a {\n  "), Some(Syntax::Css));
    assert_eq!(syntax_at(Host::Css, "a { color: red; }\n"), None);
    assert_eq!(syntax_at(Host::Css, "/* { */\n"), None);
    assert_eq!(syntax_at(Host::Jsx, "return (\n  <div>"), Some(Syntax::Jsx));
    assert_eq!(syntax_at(Host::Jsx, "// note "), None);
    assert_eq!(syntax_at(Host::Jsx, "const s = \"a "), None);
}
