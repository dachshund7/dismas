// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reads the tokens of a search into a query:
//!
//! ```text
//! query  := or                 or := and ('OR' and)*
//! and    := unary ('AND'? unary)*
//! unary  := ('-' | 'NOT') unary | '(' or ')'? | term
//! term   := field ':' op? value | field ':' '(' or ')'? | ('is' | 'has') ':' name
//!         | directive ':' value | value
//! ```
//!
//! In a field's parentheses, each bare value takes the field. NOT binds
//! tighter than AND, and AND than OR, as in Strawberry.

use std::ops::Range;

use super::{
    Directive, Directives, Field, IsFlag, Kind, Limit, MAX_DEPTH, Mode, Node, Op, Period, Problem,
    ProblemKind, Query, SortBy, SortKey, Span, Term, Test, Unit,
    lexer::{Spanned, Token, Word, tokens},
    values,
};
use crate::audio::normalize_search_text;

// The characters a rule must quote, for wildcards later
pub(super) const RESERVED: [char; 5] = ['*', '?', '@', '[', ']'];

// What a name before a colon is: a field, `is:` or `has:`, or a directive
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Name {
    Field(Field),
    Is,
    Has,
    Directive(Directive),
}

// A field that values are compared with, and the time `plays@-26w:`
// counts the plays in, the only field with one
#[derive(Clone, Copy, Debug)]
struct TermField {
    field: Field,
    period: Option<Period>,
}

impl Name {
    // The name, ignoring ASCII case
    pub(super) fn parse(name: &str) -> Option<Self> {
        if let Some(field) = Field::from_name(name) {
            Some(Self::Field(field))
        } else if name.eq_ignore_ascii_case("is") {
            Some(Self::Is)
        } else if name.eq_ignore_ascii_case("has") {
            Some(Self::Has)
        } else {
            Directive::from_name(name).map(Self::Directive)
        }
    }

    // All the names the syntax knows
    pub(super) fn all() -> impl Iterator<Item = &'static str> {
        Field::ALL
            .iter()
            .map(|field| field.name())
            .chain(["is", "has"])
            .chain(Directive::ALL.iter().map(|directive| directive.name()))
    }
}

// The query, and the version of the syntax its text needs, see
// `search_query::syntax_of()`
pub(super) fn parse(text: &str, mode: Mode) -> (Query, u32) {
    let mut parser = Parser {
        tokens: tokens(text),
        pos: 0,
        depth: 0,
        mode,
        problems: Vec::new(),
        too_deep: false,
        directive_in_search: false,
        directives: Directives::default(),
        directive_spans: Vec::new(),
        syntax: 1,
    };
    let mut nodes = Vec::new();
    loop {
        nodes.push(parser.or(None));
        // A stray ")" is ignored
        match parser.peek() {
            Some(Token::Close) => {
                let span = parser.span();
                parser.pos += 1;
                parser.rule_problem(span, ProblemKind::Incomplete);
            }
            _ => break,
        }
    }
    let root = and(nodes);
    let query = Query {
        needs: root.needs(),
        root,
        directives: parser.directives,
        problems: parser.problems,
        mode,
    };
    (query, parser.syntax)
}

struct Parser {
    tokens: Vec<Spanned>,
    pos: usize,
    depth: usize,
    mode: Mode,
    problems: Vec<Problem>,
    // Whether these problems, which are only told once, were found, rather
    // than going through the problems for each "(" or directive of a
    // pasted text
    too_deep: bool,
    directive_in_search: bool,
    directives: Directives,
    // Where the directives of a rule are, as far as it's read, but those
    // already found under a "-", NOT or OR, see `nested_directives()`
    directive_spans: Vec<Range<usize>>,
    // The version of the syntax that the names read so far need
    syntax: u32,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos).map(|spanned| &spanned.token)
    }

    fn span(&self) -> Range<usize> {
        self.tokens
            .get(self.pos)
            .map_or(0..0, |spanned| spanned.span.clone())
    }

    fn at_end(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn problem(&mut self, span: Range<usize>, kind: ProblemKind) {
        self.problems.push(Problem { span, kind });
    }

    // Takes note of the syntax that a name the text spells needs: a
    // field's, in a term, `has:` or a key of `sort:` or `pick:`, as the
    // name it goes by gives it (`Field::named()`), or a flag's, a
    // directive's or one of a directive's keys'
    fn spelled(&mut self, since: u32) {
        self.syntax = self.syntax.max(since);
    }

    // A problem only rules have
    fn rule_problem(&mut self, span: Range<usize>, kind: ProblemKind) {
        if self.mode == Mode::Rule {
            self.problem(span, kind);
        }
    }

    // The directives `at` these places of `directive_spans`, which are
    // under a "-" or NOT, or are all of a branch of an OR. They apply to
    // the whole rule, so "-sort:title" would sort upwards, and "bach OR
    // by:album" be "bach by:album": the printed rule would drop the "-" or
    // the OR. Each is told once, and not again by a "-" or an OR it's under.
    // A directive among the terms of a branch is fine, as the printed rule
    // puts the directives after the last one, "bach OR handel by:album"
    fn nested_directives(&mut self, at: &[Range<usize>]) {
        // In one pass from the first, as a pasted rule can have thousands
        // of branches: the places are in order
        let Some(from) = at.first().map(|at| at.start) else {
            return;
        };
        let mut nested = at.iter().peekable();
        let after = self.directive_spans.split_off(from);
        for (place, span) in (from..).zip(after) {
            while nested.next_if(|range| range.end <= place).is_some() {}
            if nested.peek().is_some_and(|range| range.contains(&place)) {
                self.problem(span, ProblemKind::NestedDirective);
            } else {
                self.directive_spans.push(span);
            }
        }
    }

    // A branch of an OR, and where its directives are in `directive_spans`
    // when it's nothing else, see `nested_directives()`
    fn branch(&mut self, field: Option<TermField>) -> (Node, Option<Range<usize>>) {
        let first = self.directive_spans.len();
        let node = self.and(field);
        let only_directives = (node == Node::All && self.directive_spans.len() > first)
            .then_some(first..self.directive_spans.len());
        (node, only_directives)
    }

    // Terms with OR between them; `field` is the field of the parentheses
    // they're in, if any
    fn or(&mut self, field: Option<TermField>) -> Node {
        let start = self.pos;
        let (node, only_directives) = self.branch(field);
        let mut nodes = vec![node];
        let mut directive_branches: Vec<Range<usize>> = only_directives.into_iter().collect();
        while self.peek() == Some(&Token::Or) {
            let span = self.span();
            // An OR at the start is ignored too
            if self.pos == start {
                self.rule_problem(span.clone(), ProblemKind::Incomplete);
            }
            self.pos += 1;
            // An OR at the end is ignored
            if matches!(self.peek(), None | Some(Token::Close | Token::Or)) {
                self.rule_problem(span, ProblemKind::Incomplete);
                continue;
            }
            let (node, only_directives) = self.branch(field);
            nodes.push(node);
            directive_branches.extend(only_directives);
        }
        if nodes.len() > 1 {
            self.nested_directives(&directive_branches);
        }
        or(nodes)
    }

    fn and(&mut self, field: Option<TermField>) -> Node {
        let mut nodes = Vec::new();
        loop {
            match self.peek() {
                None | Some(Token::Close | Token::Or) => break,
                Some(Token::LoneMinus) => {
                    let span = self.span();
                    self.pos += 1;
                    self.rule_problem(span, ProblemKind::Incomplete);
                }
                Some(Token::And) => {
                    let span = self.span();
                    self.pos += 1;
                    if nodes.is_empty()
                        || matches!(self.peek(), None | Some(Token::Close | Token::Or))
                    {
                        self.rule_problem(span, ProblemKind::Incomplete);
                    }
                }
                Some(_) => nodes.push(self.unary(field)),
            }
        }
        and(nodes)
    }

    fn unary(&mut self, field: Option<TermField>) -> Node {
        // Each "-" or NOT turns the term around; they're counted rather than
        // nested, so that a long run of them can't go deep
        let mut negated = false;
        while matches!(self.peek(), Some(Token::Minus | Token::Not)) {
            let span = self.span();
            self.pos += 1;
            negated = !negated;
            if matches!(
                self.peek(),
                None | Some(Token::Close | Token::Or | Token::And)
            ) {
                self.rule_problem(span, ProblemKind::Incomplete);
                return Node::All;
            }
        }
        let first_directive = self.directive_spans.len();
        let node = match self.peek() {
            Some(Token::Open) => self.group(field),
            Some(Token::Word(_)) => self.term(field),
            _ => return Node::All,
        };
        if negated {
            let under = first_directive..self.directive_spans.len();
            self.nested_directives(std::slice::from_ref(&under));
        }
        // Leaving out an unfinished term leaves out nothing
        if negated && node != Node::All {
            not(node)
        } else {
            node
        }
    }

    // Parentheses; past the deepest they can go, they're ignored
    fn group(&mut self, field: Option<TermField>) -> Node {
        let span = self.span();
        self.pos += 1;
        if self.depth >= MAX_DEPTH {
            if !self.too_deep {
                self.too_deep = true;
                self.problem(span, ProblemKind::TooDeep);
            }
            return Node::All;
        }
        self.depth += 1;
        let node = self.or(field);
        self.depth -= 1;
        match self.peek() {
            Some(Token::Close) => self.pos += 1,
            _ => self.rule_problem(span, ProblemKind::Incomplete),
        }
        node
    }

    fn term(&mut self, group_field: Option<TermField>) -> Node {
        let span = self.span();
        let Some(Token::Word(word)) = self.peek().cloned() else {
            return Node::All;
        };
        self.pos += 1;
        self.check_quotes(&word, span.clone());
        let start = word.unquoted_start();

        // A field's name, before a colon, of letters only, with the time
        // after an `@` of `plays@-26w:`
        let before = start.find(':').map(|colon| &start[..colon]);
        // A rule, which is strict, doesn't take "!composer:bach" as a word,
        // as it would find nothing
        if self.mode == Mode::Rule
            && let Some(name) = before.and_then(|before| before.strip_prefix('!'))
            && Name::parse(name.split('@').next().unwrap_or_default()).is_some()
        {
            self.problem(span, ProblemKind::LoneBang);
            return Node::All;
        }
        let (name, at) = match before.and_then(field_at) {
            Some((name, at)) => (Some(name), Some(at)),
            None => (before, None),
        };
        let name =
            name.filter(|name| !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphabetic()));
        let (Some(name), Some(before)) = (name, before) else {
            return match group_field {
                Some(field) => self.value_term(field, &word, span),
                None => self.word(&word, span),
            };
        };
        let value = word.after(before.len() + 1);

        if let Some(known) = Name::parse(name) {
            if group_field.is_some() {
                self.problem(span, ProblemKind::FieldInGroup);
                return Node::All;
            }
            return match known {
                Name::Field(field) => {
                    self.spelled(Field::named(name).map_or(1, |(_, since)| since));
                    let period = match at.map(|at| (field, Span::of_plays(at))) {
                        None => None,
                        Some((Field::Plays, Some(back))) => Some(Period::new(back)),
                        Some((Field::Plays, None)) => {
                            self.problem(span, ProblemKind::BadPeriod);
                            return Node::All;
                        }
                        Some(_) => {
                            self.problem(span, ProblemKind::PeriodNotTaken(field));
                            return Node::All;
                        }
                    };
                    self.field_term(TermField { field, period }, value, span)
                }
                Name::Is => self.flag_term(true, &word, &value, span),
                Name::Has => self.flag_term(false, &word, &value, span),
                Name::Directive(directive) => {
                    self.directive(directive, &value, span);
                    Node::All
                }
            };
        }

        // Not a name the syntax knows, so it's text, as in "Re: Bach"
        match self.mode {
            Mode::Search => {
                if let Some(field) = near_name(name) {
                    self.problem(
                        span.clone(),
                        ProblemKind::DidYouMean {
                            typed: name.to_string(),
                            field,
                        },
                    );
                }
            }
            Mode::Rule => self.problem(span.clone(), ProblemKind::NotAField(name.to_string())),
        }
        match group_field {
            Some(field) => self.value_term(field, &word, span),
            None => self.word(&word, span),
        }
    }

    // A word or a phrase, searched in the text of the tags
    fn word(&mut self, word: &Word, span: Range<usize>) -> Node {
        let text = word.text();
        let start = word.unquoted_start();
        if start == "!" && word.pieces.len() == 1 {
            self.problem(span.clone(), ProblemKind::LoneBang);
        } else if start.starts_with(['<', '>']) {
            self.problem(span.clone(), ProblemKind::NoFieldToCompare);
        } else if start.starts_with(':') {
            // As in "composer :bach", which a rule would take as two words
            self.rule_problem(span.clone(), ProblemKind::ReservedCharacter(':'));
        }
        self.check_reserved(word, span);
        let folded = normalize_search_text(&text);
        if folded.is_empty() {
            Node::All
        } else {
            Node::Word(folded)
        }
    }

    // A field and what follows its colon
    fn field_term(&mut self, field: TermField, value: Word, span: Range<usize>) -> Node {
        if value.unquoted_start().starts_with(':') {
            self.problem(span, ProblemKind::Reserved);
            return Node::All;
        }
        if !value.is_empty() {
            return self.value_term(field, &value, span);
        }
        // `composer:(bach OR handel)`, and Strawberry's spaces after the
        // colon, as in a pasted "Composer: Bach"
        match self.peek() {
            Some(Token::Open) => self.group(Some(field)),
            Some(Token::Word(next)) if !has_known_name(next) => {
                let span = self.span();
                let Some(Token::Word(value)) = self.peek().cloned() else {
                    unreachable!()
                };
                self.pos += 1;
                // Not a term of its own, so `term()` didn't check it
                self.check_quotes(&value, span.clone());
                self.value_term(field, &value, span)
            }
            _ => {
                // Unfinished; at the end, it's being typed
                self.rule_problem(span, ProblemKind::Incomplete);
                Node::All
            }
        }
    }

    // A field's term, from its value with the operator before it
    fn value_term(&mut self, of: TermField, value: &Word, span: Range<usize>) -> Node {
        let field = of.field;
        let start = value.unquoted_start();
        let (op, op_len) = [
            ("==", Op::Equals),
            ("!=", Op::Equals),
            ("<>", Op::Equals),
            ("<=", Op::LessOrEqual),
            (">=", Op::GreaterOrEqual),
            ("=", Op::Equals),
            ("<", Op::Less),
            (">", Op::Greater),
        ]
        .into_iter()
        .find(|(prefix, _)| start.starts_with(prefix))
        .map_or((Op::Contains, 0), |(prefix, op)| (op, prefix.len()));
        let negated = start.starts_with("!=") || start.starts_with("<>");
        let value = value.after(op_len);
        self.check_reserved(&value, span.clone());
        let mut raw = value.text();
        if value.is_empty() {
            self.rule_problem(span, ProblemKind::Incomplete);
            return Node::All;
        }
        // A range whose end is still being typed reads as open at the end of
        // the text, see `values::numbers()`, but not before more text, as
        // when a rule is printed with its directives after it
        let ordered = values::ordered(field, op, &raw, self.at_end());
        let typed_range = ordered.as_ref().is_some_and(|(_, opened)| *opened);
        let test = match (field.kind(), ordered) {
            (_, Some((test, _))) => test,
            (Kind::Path, None) => values::path(op, &raw),
            (_, None) => match op {
                Op::Contains => Ok(Test::Contains(normalize_search_text(&raw))),
                Op::Equals => {
                    // An error in a search too, so that a search without
                    // one prints a rule that can be saved
                    let text = normalize_search_text(&raw);
                    if text.is_empty() {
                        self.problem(span.clone(), ProblemKind::EqualsEmpty(field));
                    }
                    Ok(Test::Equals(text))
                }
                _ => Err(ProblemKind::CantCompare(field)),
            },
        };
        let test = match test {
            // A search keeps it as it reads, so that a rule printed from the
            // search finds the same
            Ok(test) if typed_range && self.mode == Mode::Search => {
                raw = values::open_range(&raw);
                test
            }
            Ok(test) if !typed_range => test,
            // A value still being typed is left out until it's whole
            Ok(_) | Err(ProblemKind::Incomplete) => {
                self.rule_problem(span, ProblemKind::Incomplete);
                return Node::All;
            }
            Err(kind) => {
                self.problem(span, kind);
                return Node::All;
            }
        };
        let term = Node::Term(Term {
            field,
            period: of.period,
            op,
            raw,
            test,
        });
        if negated { not(term) } else { term }
    }

    // `is:` and `has:`, whose values follow their colons: a pasted "This
    // Is: Bach" is text to a search. A rule, which is strict, doesn't take
    // "is: live" as two words
    fn flag_term(&mut self, is: bool, word: &Word, value: &Word, span: Range<usize>) -> Node {
        if value.is_empty() {
            if self.at_end() || self.mode == Mode::Rule {
                self.rule_problem(span, ProblemKind::Incomplete);
                return Node::All;
            }
            return self.word(word, span);
        }
        let name = value.text();
        if is {
            if let Some(flag) = IsFlag::from_name(&name) {
                self.spelled(flag.since());
                if flag == IsFlag::Missing && self.mode == Mode::Rule {
                    self.problem(span, ProblemKind::MissingInRule);
                    return Node::All;
                }
                Node::Is(flag)
            } else {
                self.problem(span, ProblemKind::UnknownFlag(name));
                Node::All
            }
        } else {
            if let Some((field, since)) = Field::named(&name) {
                self.spelled(since);
                Node::Has(field)
            } else {
                self.problem(span, ProblemKind::UnknownField(name));
                Node::All
            }
        }
    }

    // `sort:`, `pick:`, `limit:` and `by:`, which only rules take
    fn directive(&mut self, directive: Directive, value: &Word, span: Range<usize>) {
        if self.mode == Mode::Search {
            if !self.directive_in_search {
                self.directive_in_search = true;
                self.problem(span, ProblemKind::DirectiveInSearch);
            }
            return;
        }
        self.directive_spans.push(span.clone());
        self.spelled(directive.since());
        let text = value.text();
        let bad = || ProblemKind::BadDirective(directive.name());
        let ok = match directive {
            Directive::Sort | Directive::Pick => {
                let list = if directive == Directive::Sort {
                    &mut self.directives.sort
                } else {
                    &mut self.directives.pick
                };
                match sort_keys(&text, list) {
                    Some((keys, since)) => {
                        list.extend(keys);
                        self.spelled(since);
                        true
                    }
                    None => false,
                }
            }
            Directive::Per => {
                let per = super::Per::from_text(&text);
                if let Some(per) = per {
                    self.spelled(per.key.since());
                }
                self.directives.per = per.or(self.directives.per);
                per.is_some()
            }
            Directive::Limit => {
                let limit = match text.parse::<u32>() {
                    Ok(count) => Some(Limit::Count(count)),
                    Err(_) => values::duration(&text)
                        .and_then(|seconds| u64::try_from(seconds).ok())
                        .map(Limit::Duration),
                }
                .filter(|limit| !matches!(limit, Limit::Count(0) | Limit::Duration(0)));
                self.directives.limit = limit.or(self.directives.limit);
                limit.is_some()
            }
            Directive::By => {
                let unit = Unit::from_name(&text);
                if let Some(unit) = unit {
                    self.spelled(unit.since());
                }
                self.directives.by = unit.unwrap_or(self.directives.by);
                unit.is_some()
            }
        };
        if !ok {
            self.problem(span, bad());
        }
    }

    // The quotes a rule refuses: one that isn't closed, as the phrase would
    // take in the rest of the rule, its `by:` too; and one inside a word,
    // which a search reads as text, as in 12" Single, but which in a rule is
    // more likely a phrase whose opening quote was left out. A rule printed
    // from a search has neither, as the printer puts such a word in quotes
    fn check_quotes(&mut self, word: &Word, span: Range<usize>) {
        if word.unclosed {
            self.rule_problem(span, ProblemKind::Incomplete);
        } else if word
            .pieces
            .iter()
            .any(|piece| !piece.quoted && piece.text.contains('"'))
        {
            self.rule_problem(span, ProblemKind::QuoteInWord);
        }
    }

    // In a rule, values with the characters that wildcards will need must
    // be quoted
    fn check_reserved(&mut self, word: &Word, span: Range<usize>) {
        if self.mode != Mode::Rule {
            return;
        }
        let reserved = word
            .pieces
            .iter()
            .filter(|piece| !piece.quoted)
            .flat_map(|piece| piece.text.chars())
            .find(|c| RESERVED.contains(c));
        if let Some(character) = reserved {
            self.problem(span, ProblemKind::ReservedCharacter(character));
        }
    }
}

// The keys of `sort:` or `pick:`, e.g. "-added,album", to go after the
// `earlier` ones of the same directive, and the syntax their names need;
// none if one isn't known, or if a random order isn't the last, or has a
// "-", which would mean nothing
fn sort_keys(text: &str, earlier: &[SortKey]) -> Option<(Vec<SortKey>, u32)> {
    if text.is_empty() {
        return None;
    }
    let mut syntax = 1;
    let keys: Vec<SortKey> = text
        .split(',')
        .map(|key| {
            let (descending, name) = match key.strip_prefix('-') {
                Some(name) => (true, name),
                None => (false, key),
            };
            let (by, since) = SortBy::from_name(name)?;
            syntax = syntax.max(since);
            Some(SortKey { by, descending })
        })
        .collect::<Option<_>>()?;
    let all: Vec<&SortKey> = earlier.iter().chain(&keys).collect();
    let misplaced = all
        .iter()
        .enumerate()
        .any(|(i, key)| key.by.is_random() && (key.descending || i + 1 < all.len()));
    (!misplaced).then_some((keys, syntax))
}

// Whether a word starts with the name of a field, a flag or a directive and
// its colon, so that a field before it doesn't take it as its value
fn has_known_name(word: &Word) -> bool {
    let start = word.unquoted_start();
    start
        .split_once(':')
        .is_some_and(|(name, _)| Name::parse(name).is_some() || field_at(name).is_some())
}

// The name of a field and the text after its `@`, as in `plays@-26w`. Only
// a field's, so that other text with an `@` before a colon stays text
fn field_at(before_colon: &str) -> Option<(&str, &str)> {
    before_colon
        .split_once('@')
        .filter(|(name, _)| Field::from_name(name).is_some())
}

// The terms together, without the ones that match every track
pub(super) fn and(nodes: Vec<Node>) -> Node {
    let mut flat = Vec::new();
    for node in nodes {
        match node {
            Node::All => (),
            Node::And(inner) => flat.extend(inner),
            node => flat.push(node),
        }
    }
    match flat.len() {
        0 => Node::All,
        1 => flat.pop().unwrap(),
        _ => Node::And(flat),
    }
}

// Either of the terms. The ones that match every track are empty or
// unfinished, as in "bach OR composer:" while it's typed, so they're left
// out rather than making the whole match every track
fn or(nodes: Vec<Node>) -> Node {
    let mut flat = Vec::new();
    for node in nodes {
        match node {
            Node::All => (),
            Node::Or(inner) => flat.extend(inner),
            node => flat.push(node),
        }
    }
    match flat.len() {
        0 => Node::All,
        1 => flat.pop().unwrap(),
        _ => Node::Or(flat),
    }
}

fn not(node: Node) -> Node {
    match node {
        Node::Not(inner) => *inner,
        node => Node::Not(Box::new(node)),
    }
}

// The name of a field, a flag or a directive close to what was typed, as
// "composer" is to "composr", for a hint. Only the names whose length is
// close enough are compared, as the edits are at least the difference,
// and a pasted name can be any length
fn near_name(typed: &str) -> Option<&'static str> {
    let len = typed.chars().count();
    if len < 4 {
        return None;
    }
    let most = if len >= 7 { 2 } else { 1 };
    let typed = typed.to_ascii_lowercase();
    Name::all()
        .filter(|name| name.chars().count().abs_diff(len) <= most)
        .map(|name| (distance(&typed, name), name))
        .filter(|(distance, _)| *distance <= most)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, name)| name)
}

// The edits from one text to another, a swap of two letters next to each
// other counting as one
fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}
