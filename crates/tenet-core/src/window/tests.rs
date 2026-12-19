//! La fenêtre donne, dans son texte, exactement l'arbre de l'analyse complète ; le parcours
//! morceau par morceau, exactement sa structure, ses replis et ses erreurs.

use std::fmt::Write;

use super::*;
use crate::Document;
use crate::history::Kind;

/// Une classe PHP réaliste, nommée d'après `n` : docblocs, attributs, constantes, propriétés,
/// heredoc et nowdoc, SQL et HTML dans des chaînes, fermetures, `match`, `switch`, `try`, tableaux
/// sur plusieurs lignes, interpolations.
fn php_class(s: &mut String, n: usize) {
    let _ = write!(
        s,
        r#"/**
 * Service {n} : la doc d'une classe.
 */
#[Attribute(Attribute::TARGET_CLASS)]
final class Service{n} extends BaseService{n} implements Contract, \Countable
{{
    use Loggable{n};

    public const LIMIT = {n};
    private const TABLE = 'users_{n}';
    protected array $items = [
        'alpha' => 1,
        'beta' => [1, 2, 3],
        "gamma{n}" => null,
    ];
    private ?Repository $repo = null;

    public function __construct(private readonly Clock $clock, int ...$ids)
    {{
        parent::__construct($clock);
        $this->items['ids'] = $ids;
    }}

    /**
     * @param int $a
     * @return array<int, string>
     */
    public function find{n}(int $a, string $b = 'x'): ?array
    {{
        $sql = "SELECT id, name FROM users_{n} WHERE id = $a AND name = '{{$b}}'";
        $html = <<<HTML
<div class="row-{n}">{{$b}} <span>$a</span></div>
HTML;
        $raw = <<<'SQL'
UPDATE t SET a = 1 WHERE b = 2
SQL;
        $f = function ($x) use ($a) {{ return $x * $a; }};
        $g = fn($y) => $y + {n};
        foreach ($this->items as $k => $v) {{
            if ($k === '{n}' || $v instanceof \Traversable) {{
                $a += match (true) {{
                    $v > 10 => 2,
                    default => 3,
                }};
            }} elseif ($k) {{
                continue;
            }}
        }}
        switch ($a % 3) {{
            case 0:
                $a++;
                break;
            default:
                $a--;
        }}
        try {{
            $r = $this->repo?->load($a) ?? throw new \RuntimeException("no {n}");
        }} catch (\RuntimeException | \LogicException $e) {{
            return null;
        }} finally {{
            $this->clock->tick();
        }}
        return [$sql, $html, $raw, $f(2), $g(3), self::LIMIT, static::TABLE];
    }}

    public static function make{n}(): static
    {{
        return new static(new SystemClock(), 1, 2, 3);
    }}

    public function count(): int
    {{
        return \count($this->items);
    }}
}}

interface Contract{n}
{{
    public function find{n}(int $a, string $b = 'x'): ?array;
}}

enum Status{n}: string
{{
    case Active = 'active';
    case Gone = 'gone';
}}

function helper_{n}(array $rows): array
{{
    return array_map(fn($r) => $r['id'] ?? {n}, $rows);
}}

"#
    );
}

/// Un fichier PHP de plus de `bytes` octets fait de classes renommées, avec de loin en loin un
/// passage en HTML (`?> … <?php`) au niveau du fichier.
pub(crate) fn php_file(bytes: usize) -> String {
    let mut s = String::from("<?php\n\ndeclare(strict_types=1);\n\nnamespace App\\Generated;\n\nuse App\\Base\\{Repository, Clock};\nuse function App\\helpers\\load;\n\n");
    let mut n = 0;
    while s.len() < bytes {
        php_class(&mut s, n);
        if n % 40 == 39 {
            let _ = write!(s, "?>\n<section class=\"block-{n}\">\n  <p><?= htmlspecialchars($title{n}) ?></p>\n</section>\n<?php\n\n");
        }
        n += 1;
    }
    s
}

/// Une seule classe énorme : les points de reprise sont entre ses méthodes, voire dans leurs
/// corps, avec la classe pour contexte.
fn php_one_class(bytes: usize) -> String {
    let mut s = String::from("<?php\nnamespace App;\n\nuse Foo\\Bar;\n\nclass Huge extends Bar\n{\n");
    let mut i = 0;
    while s.len() < bytes {
        let _ = write!(
            s,
            "    /** Méthode {i}. */\n    public function method{i}(int $a, string $b = 'x'): int\n    {{\n        $total = $a + strlen($b);\n        foreach ($this->items as $k => $v) {{\n            $total += $k * {i};\n        }}\n        if ($total > {i}) {{\n            return $this->method{}($total, \"needle {i}\");\n        }}\n        return $total;\n    }}\n\n",
            i + 1
        );
        i += 1;
    }
    s.push_str("}\n");
    s
}

fn full_tree(lang: Language, rope: &Rope) -> Tree {
    let mut parser = Parser::new();
    parser.set_language(&crate::syntax::ts_language(lang).unwrap()).unwrap();
    crate::syntax::parse_ranges(lang, &mut parser, rope, None, &[]).unwrap()
}

/// Les nœuds (début, fin, sorte) entièrement dans `r` (avant sa fin : un bloc coupé au bord de
/// la fenêtre s'y arrête), sans les nœuds vides.
fn nodes_in(tree: &Tree, r: &Range<usize>) -> Vec<(usize, usize, u16)> {
    let mut out = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(n) = stack.pop() {
        if n.end_byte() <= r.start || n.start_byte() >= r.end {
            continue;
        }
        if n.start_byte() >= r.start && n.end_byte() < r.end && n.end_byte() > n.start_byte() {
            out.push((n.start_byte(), n.end_byte(), n.kind_id()));
        }
        let mut c = n.walk();
        stack.extend(n.children(&mut c));
    }
    out.sort();
    out
}

/// Fenêtre dès 2 Mo pour ce fil : des fichiers de 3 Mo suffisent (l'analyse complète qui sert de
/// référence va deux fois plus vite qu'au-delà du vrai seuil).
fn small_threshold() {
    TEST_WINDOW_BYTES.with(|c| c.set(Some(2 << 20)));
}

/// Les erreurs de syntaxe de l'analyse complète d'un fichier PHP, comme les donne `Document::syntax_errors`.
fn full_errors(rope: &Rope, full: &Tree) -> Vec<(Range<usize>, String)> {
    let len = rope.len_chars();
    crate::fold::syntax_errors(full, Language::Php, rope, 200)
        .into_iter()
        .map(|(r, m)| {
            let (a, b) = (rope.byte_to_char(r.start), rope.byte_to_char(r.end));
            (a..b.max(a + 1).min(len.max(a)), m)
        })
        .collect()
}

/// Attend que les analyses sur d'autres fils (fenêtre, parcours) soient finies et reprises.
fn settle(doc: &mut Document) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while doc.syntax_pending() {
        doc.poll_syntax();
        assert!(std::time::Instant::now() < until, "analyse jamais finie");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// L'arbre de la fenêtre est celui de l'analyse complète, nœud pour nœud, dans son texte ; et
/// les couleurs des lignes de la fenêtre sont les mêmes.
fn check_window(doc: &Document, full: &Tree) -> Range<usize> {
    let body = doc.syntax_covered().expect("fenêtre");
    assert!(body.len() < 4 * MARGIN + 4 * CHUNK, "fenêtre trop grande : {body:?}");
    let tree = doc.tree().unwrap();
    // La virgule qui finit la dernière ligne d'une liste n'est pas analysée (voir `Restart::cut`).
    let mut end = body.end;
    while end > body.start && (doc.rope.byte(end - 1) as char).is_ascii_whitespace() {
        end -= 1;
    }
    let parsed = body.start..if end > body.start && doc.rope.byte(end - 1) == b',' { end - 1 } else { body.end };
    let (a, b) = (nodes_in(&tree, &parsed), nodes_in(full, &parsed));
    assert!(a.len() > 1000, "{}", a.len());
    if a != b {
        let k = a.iter().zip(&b).position(|(x, y)| x != y).unwrap_or(a.len().min(b.len()));
        let at = a.get(k).or(b.get(k)).unwrap().0;
        panic!("arbres différents vers l'octet {at} (ligne {}) dans {body:?} : {:?} / {:?}", doc.rope.byte_to_line(at), a.get(k), b.get(k));
    }
    // Les couleurs : celles d'une syntaxe complète du même texte.
    let (l0, l1) = (doc.rope.byte_to_line(body.start), doc.rope.byte_to_line(body.end));
    let probe = l0..(l0 + 400).min(l1);
    let reference = full_highlights(doc, full, probe.clone());
    assert_eq!(doc.highlight_lines(probe.clone()), reference, "couleurs {probe:?}");
    body
}

/// Les couleurs de `lines` avec l'arbre complet `full`.
fn full_highlights(doc: &Document, full: &Tree, lines: Range<usize>) -> Vec<Vec<(usize, usize, crate::Highlight)>> {
    let mut syn = crate::syntax::Syntax::new(doc.language, &Rope::from_str("<?php\n")).unwrap();
    syn.replace_tree_for_tests(full.clone());
    syn.highlight_lines(&doc.rope, lines)
}

#[test]
fn window_matches_full_parse_across_the_file() {
    small_threshold();
    let text = php_file(3 << 20);
    let mut doc = Document::new(&text, Language::Php);
    let full = full_tree(Language::Php, &doc.rope);
    // À l'ouverture : la fenêtre du début.
    assert_eq!(doc.syntax_covered().unwrap().start, 0);
    check_window(&doc, &full);
    // La vue descend : la fenêtre suit, au milieu puis à la fin.
    for frac in [0.37, 0.5, 0.81, 1.0] {
        let line = ((doc.len_lines() as f64 * frac) as usize).min(doc.len_lines() - 1);
        doc.set_view_lines(line.saturating_sub(60)..line);
        settle(&mut doc);
        let body = check_window(&doc, &full);
        let at = doc.rope.line_to_byte(line.saturating_sub(60));
        assert!(body.start <= at && body.end >= doc.rope.line_to_byte(line), "{frac} : {body:?} ne couvre pas la vue");
    }
}

#[test]
fn window_inside_one_huge_class() {
    small_threshold();
    let text = php_one_class(3 << 20);
    let mut doc = Document::new(&text, Language::Php);
    let full = full_tree(Language::Php, &doc.rope);
    let line = doc.len_lines() / 2;
    doc.set_view_lines(line..line + 50);
    settle(&mut doc);
    check_window(&doc, &full);
    // Défilement collant : la classe et la méthode, à leurs vraies lignes, avec leurs vraies fins.
    let mid = line + 25;
    let expected = crate::sticky::scopes_at(&full, mid);
    assert!(!expected.is_empty());
    assert_eq!(doc.sticky_scopes(mid), expected);
}

#[test]
fn outline_folds_and_errors_of_the_whole_file() {
    small_threshold();
    // Quelques erreurs de syntaxe, loin les unes des autres.
    let mut text = php_file(3 << 20);
    for frac in [0.2, 0.6, 0.9] {
        let at = text[(text.len() as f64 * frac) as usize..].find("        $g = fn").unwrap() + (text.len() as f64 * frac) as usize;
        text.insert_str(at, "        $broken = (1 + ;\n");
    }
    let mut doc = Document::new(&text, Language::Php);
    settle(&mut doc);
    let rope = doc.rope.clone();
    let full = full_tree(Language::Php, &rope);
    let config = crate::syntax::config(Language::Php).unwrap();
    let key = |v: &[OutlineItem]| v.iter().map(|i| (i.kind, i.name.clone(), i.line, i.top_line, i.end_line, i.depth)).collect::<Vec<_>>();
    let expected = crate::outline::outline_parts(config, Language::Php, &full, &rope, &mut None);
    assert!(expected.len() > 1000);
    let (got, want) = (key(doc.outline()), key(&expected));
    if let Some(k) = got.iter().zip(&want).position(|(a, b)| a != b) {
        panic!("structure différente à {k} : {:?} / {:?}", got[k], want[k]);
    }
    assert_eq!(got.len(), want.len());
    let errors = full_errors(&rope, &full);
    assert!(errors.len() >= 3);
    assert_eq!(doc.syntax_errors(), errors);
    // Les replis des lignes de la fenêtre, et ceux d'une classe qui en dépasse le bord.
    let body = doc.syntax_covered().unwrap();
    let (l0, l1) = (rope.byte_to_line(body.start), rope.byte_to_line(body.end));
    for line in l0..l1 {
        assert_eq!(doc.fold_range(line), crate::fold::fold_end(&full, line).map(|e| (line, e)), "repli ligne {line}");
    }
}

#[test]
fn edits_inside_and_outside_the_window() {
    small_threshold();
    let text = php_file(3 << 20);
    let mut doc = Document::new(&text, Language::Php);
    let line = doc.len_lines() / 2;
    doc.set_view_lines(line..line + 50);
    settle(&mut doc);
    check_window(&doc, &full_tree(Language::Php, &doc.rope));
    // Dans la fenêtre : une méthode ajoutée, un commentaire ouvert puis refermé.
    let at = doc.line_start(line + 10);
    doc.apply(vec![(at..at, "    public function added() { return \"x {$a} y\"; }\n".into())], Kind::Other);
    let at2 = doc.line_start(line + 30);
    doc.apply(vec![(at2..at2, "/* commentaire ".into())], Kind::Other);
    settle(&mut doc);
    doc.apply(vec![(at2 + 15..at2 + 15, "fermé */".into())], Kind::Other);
    settle(&mut doc);
    check_window(&doc, &full_tree(Language::Php, &doc.rope));
    // Avant la fenêtre : des fonctions ajoutées au niveau du fichier.
    let top = doc.rope.byte_to_char(doc.rope.to_string().find("/**\n * Service 3 ").unwrap());
    doc.apply(vec![(top..top, "function early() {}\n\n".repeat(30))], Kind::Other);
    settle(&mut doc);
    check_window(&doc, &full_tree(Language::Php, &doc.rope));
    // Une accolade de trop avant la fenêtre : le fichier est cassé, mais la fenêtre reste bornée.
    doc.apply(vec![(top..top, "{\n".into())], Kind::Other);
    settle(&mut doc);
    let body = doc.syntax_covered().unwrap();
    assert!(body.len() < 2 * MAX_PIECE + 2 * MARGIN, "{body:?}");
    assert!(!doc.syntax_errors().is_empty());
    // Annulé : retour à l'arbre d'avant.
    doc.undo();
    settle(&mut doc);
    let full = full_tree(Language::Php, &doc.rope);
    check_window(&doc, &full);
    assert_eq!(doc.syntax_errors(), full_errors(&doc.rope, &full));
}

#[test]
fn replacing_everything_rebuilds_a_window() {
    small_threshold();
    let text = php_file(3 << 20);
    let mut doc = Document::new(&text, Language::Php);
    let line = doc.len_lines() / 3;
    doc.set_view_lines(line..line + 50);
    settle(&mut doc);
    // Tout remplacé par un autre gros texte (coller sur tout) : jamais l'arbre entier.
    let other = php_one_class(3 << 20);
    let all = doc.rope.len_chars();
    doc.apply(vec![(0..all, other)], Kind::Other);
    settle(&mut doc);
    let body = check_window(&doc, &full_tree(Language::Php, &doc.rope));
    assert!(body.len() < MAX_BODY);
    // Et un petit fichier devenu gros par un collage passe à la fenêtre.
    let mut small = Document::new("<?php\n$a = 1;\n", Language::Php);
    let end = small.rope.len_chars();
    small.apply(vec![(end..end, php_file(3 << 20))], Kind::Other);
    settle(&mut small);
    check_window(&small, &full_tree(Language::Php, &small.rope));
}

/// Un JSON, et du JavaScript : la règle des points de reprise ne dépend pas de la grammaire.
#[test]
fn other_languages() {
    small_threshold();
    let mut json = String::from("{\n  \"items\": [\n");
    let mut i = 0;
    while json.len() < 3 << 20 {
        let _ = writeln!(json, "    {{\"id\": {i}, \"name\": \"item {i}\", \"tags\": [\"a\", \"b\"], \"nested\": {{\"x\": {i}.5, \"y\": null}}}},");
        i += 1;
    }
    json.push_str("    {\"id\": -1}\n  ]\n}\n");
    let mut js = String::new();
    let mut i = 0;
    while js.len() < 3 << 20 {
        let _ = writeln!(js, "export class Widget{i} extends Base {{\n  constructor(a) {{\n    super(a);\n    this.items = [1, 2, `t ${{a}}`];\n  }}\n  render() {{\n    return html`<p>${{this.items.length}}</p>`;\n  }}\n}}\n\nexport function helper{i}(list, key) {{\n  return list.filter((d) => d.id === key && d.n > {i});\n}}\n");
        i += 1;
    }
    for (lang, text) in [(Language::Json, json), (Language::JavaScript, js)] {
        let mut doc = Document::new(&text, lang);
        let full = full_tree(lang, &doc.rope);
        let line = doc.len_lines() * 2 / 3;
        doc.set_view_lines(line..line + 50);
        settle(&mut doc);
        check_window(&doc, &full);
    }
}

/// Sous le vrai seuil, l'arbre entier : un fichier de 3 Mo garde toutes les analyses.
#[test]
fn below_the_threshold_the_whole_tree() {
    let doc = Document::new(&php_file(3 << 20), Language::Php);
    assert!(!doc.windowed());
    assert_eq!(doc.tree().unwrap().root_node().end_byte(), doc.rope.len_bytes());
}

/// Seuils de ce fil pour les fichiers rangés ou ouverts en fenêtre sous `WINDOW_BYTES` : arbre
/// complet jusqu'à 8 Mo, fenêtre à l'ouverture au-delà de `open`, rangé au-delà de 512 Ko.
fn park_thresholds(open: usize) {
    TEST_WINDOW_BYTES.with(|c| c.set(Some(8 << 20)));
    TEST_FULL_OPEN_BYTES.with(|c| c.set(Some(open)));
    TEST_PARK_BYTES.with(|c| c.set(Some(512 << 10)));
}

/// Tous les nœuds de l'arbre (début, fin, sorte).
fn all_nodes(tree: &Tree) -> Vec<(usize, usize, u16)> {
    nodes_in(tree, &(0..usize::MAX))
}

fn outline_key(v: &[OutlineItem]) -> Vec<(crate::outline::ItemKind, String, usize, usize, usize, usize)> {
    v.iter().map(|i| (i.kind, i.name.clone(), i.line, i.top_line, i.end_line, i.depth)).collect()
}

/// Un texte de quelques Mo avec quelques erreurs de syntaxe, loin les unes des autres.
fn php_with_errors(bytes: usize) -> String {
    let mut text = php_file(bytes);
    for frac in [0.2, 0.6, 0.9] {
        let at = text[(text.len() as f64 * frac) as usize..].find("        $g = fn").unwrap() + (text.len() as f64 * frac) as usize;
        text.insert_str(at, "        $broken = (1 + ;\n");
    }
    text
}

/// Entre le seuil d'ouverture en fenêtre et `WINDOW_BYTES` : la fenêtre donne les couleurs à
/// l'ouverture, puis l'arbre complet arrive d'un autre fil, modifications faites entre-temps
/// comprises, exactement celui de l'analyse complète, avec sa structure et ses erreurs.
#[test]
fn shown_file_gets_its_whole_tree() {
    park_thresholds(1 << 20);
    let mut doc = Document::new(&php_with_errors(2 << 20), Language::Php);
    assert!(doc.windowed());
    let line = doc.len_lines() / 2;
    let at = doc.line_start(line);
    doc.apply(vec![(at..at, "function typed_meanwhile() { return 1; }\n".into())], Kind::Other);
    settle(&mut doc);
    assert!(!doc.windowed());
    let full = full_tree(Language::Php, &doc.rope);
    assert!(all_nodes(&doc.tree().unwrap()) == all_nodes(&full), "arbre complet différent");
    let config = crate::syntax::config(Language::Php).unwrap();
    assert_eq!(outline_key(doc.outline_sync()), outline_key(&crate::outline::outline_parts(config, Language::Php, &full, &doc.rope, &mut None)));
    assert_eq!(doc.syntax_errors(), full_errors(&doc.rope, &full));
    assert!(doc.syntax_errors().len() >= 3);
}

/// Un onglet caché est rangé en fenêtre : sa structure, ses erreurs et ses déclarations sont
/// celles de l'arbre complet (tirées de lui, sans parcours du fichier), sa fenêtre est celle de
/// l'analyse complète, les fins des blocs qui la débordent aussi ; modifié pendant ce temps, puis
/// affiché de nouveau, il retrouve l'arbre complet du texte modifié.
#[test]
fn hidden_file_is_parked_then_restored() {
    park_thresholds(4 << 20);
    let mut doc = Document::new(&php_with_errors(2 << 20), Language::Php);
    assert!(!doc.windowed());
    let outline = outline_key(doc.outline_sync());
    let errors = doc.syntax_errors();
    let decls = crate::phpcheck::declarations(doc.tree().unwrap().root_node(), doc.rope.to_string().as_bytes());
    let line = doc.len_lines() * 2 / 3;
    doc.set_cursor(doc.line_start(line), false);
    // Un onglet caché depuis peu n'est pas rangé.
    assert!(doc.set_shown_after(false, std::time::Duration::from_secs(60)).is_some());
    assert!(!doc.windowed());
    assert_eq!(doc.set_shown_after(false, std::time::Duration::ZERO), None);
    settle(&mut doc);
    assert!(doc.windowed());
    let full = full_tree(Language::Php, &doc.rope);
    let body = check_window(&doc, &full);
    assert!(body.start <= doc.rope.line_to_byte(line) && doc.rope.line_to_byte(line) < body.end, "{body:?}");
    assert_eq!(outline_key(doc.outline()), outline);
    assert_eq!(doc.syntax_errors(), errors);
    assert_eq!(doc.php_decls(), Some(&decls));
    let (l0, l1) = (doc.rope.byte_to_line(body.start), doc.rope.byte_to_line(body.end));
    for l in l0..l1 {
        assert_eq!(doc.fold_range(l), crate::fold::fold_end(&full, l).map(|e| (l, e)), "repli ligne {l}");
    }
    // La vue part ailleurs : les points de reprise tirés de l'arbre complet suffisent.
    doc.set_view_lines(100..150);
    settle(&mut doc);
    check_window(&doc, &full);
    // Modifié caché (remplacer dans le projet…), puis affiché.
    let at = doc.line_start(120);
    doc.apply(vec![(at..at, "function while_hidden() {}\n".into())], Kind::Other);
    settle(&mut doc);
    let full = full_tree(Language::Php, &doc.rope);
    check_window(&doc, &full);
    assert_eq!(doc.syntax_errors(), full_errors(&doc.rope, &full));
    assert_eq!(doc.set_shown_after(true, std::time::Duration::ZERO), None);
    settle(&mut doc);
    assert!(!doc.windowed());
    assert!(all_nodes(&doc.tree().unwrap()) == all_nodes(&full), "arbre complet différent");
    assert_eq!(doc.syntax_errors(), full_errors(&doc.rope, &full));
}

#[test]
fn shifting_ranges_and_restarts() {
    let e = |start: usize, old_end: usize, new_end: usize| InputEdit {
        start_byte: start,
        old_end_byte: old_end,
        new_end_byte: new_end,
        start_position: Point::default(),
        old_end_position: Point::default(),
        new_end_position: Point::default(),
    };
    // Avant : décalée ; après : intacte ; dedans : agrandie ou réduite.
    assert_eq!(shift_range(&(100..200), &e(10, 20, 25)), 105..205);
    assert_eq!(shift_range(&(100..200), &e(300, 310, 300)), 100..200);
    assert_eq!(shift_range(&(100..200), &e(150, 150, 160)), 100..210);
    assert_eq!(shift_range(&(100..200), &e(150, 180, 150)), 100..170);
    assert_eq!(shift_range(&(100..200), &e(90, 120, 95)), 90..175);
    let r = Restart { at: 500, cut: 500, ctx: vec![0..5, 100..120], closers: "}".into(), sum: 1 };
    assert_eq!(r.shifted(&e(200, 210, 200)).map(|r| (r.at, r.ctx)), Some((490, vec![0..5, 100..120])));
    assert_eq!(r.shifted(&e(110, 111, 111)), None);
    assert_eq!(r.shifted(&e(500, 500, 501)), None);
    assert_eq!(r.shifted(&e(600, 610, 600)).map(|r| r.at), Some(500));
}




