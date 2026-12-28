//! Small linear-time regular expression matcher for configurable log patterns.
use anyhow::{bail, ensure, Context, Result};

#[derive(Clone, Debug)]
enum Class {
    Any,
    Literal(char),
    Set { negated: bool, items: Vec<Item> },
}

#[derive(Clone, Debug)]
enum Item {
    Range(char, char),
    Digit(bool),
    Space(bool),
    Word(bool),
}

impl Item {
    fn matches(&self, c: char) -> bool {
        match self {
            Self::Range(a, b) => *a <= c && c <= *b,
            Self::Digit(n) => c.is_ascii_digit() != *n,
            Self::Space(n) => c.is_whitespace() != *n,
            Self::Word(n) => (c.is_alphanumeric() || c == '_') != *n,
        }
    }
}

impl Class {
    fn matches(&self, c: char) -> bool {
        match self {
            Self::Any => c != '\n',
            Self::Literal(l) => *l == c,
            Self::Set { negated, items } => items.iter().any(|i| i.matches(c)) != *negated,
        }
    }
}

#[derive(Clone, Debug)]
enum Ast {
    Char(Class),
    Concat(Vec<Ast>),
    Alt(Vec<Ast>),
    Repeat(Box<Ast>, usize, Option<usize>),
    Start,
    End,
}

#[derive(Clone, Debug)]
enum Inst {
    Consume(Class, usize),
    Split(usize, usize),
    Start(usize),
    End(usize),
    Accept,
}

#[derive(Clone, Debug)]
pub struct Pattern {
    inst: Vec<Inst>,
    entry: usize,
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek();
        if c.is_some() {
            self.pos += 1;
        }
        c
    }

    fn alt(&mut self, depth: usize) -> Result<Ast> {
        ensure!(depth < 32, "log pattern nesting is too deep");
        let mut alternatives = vec![self.concat(depth)?];
        while self.peek() == Some('|') {
            self.pos += 1;
            alternatives.push(self.concat(depth)?);
        }
        if alternatives.len() == 1 {
            Ok(alternatives.remove(0))
        } else {
            Ok(Ast::Alt(alternatives))
        }
    }

    fn concat(&mut self, depth: usize) -> Result<Ast> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.atom(depth)?;
            let repeated = match self.peek() {
                Some('*') => {
                    self.pos += 1;
                    Some((0, None))
                }
                Some('+') => {
                    self.pos += 1;
                    Some((1, None))
                }
                Some('?') => {
                    self.pos += 1;
                    Some((0, Some(1)))
                }
                Some('{') => self.braces()?,
                _ => None,
            };
            if let Some((min, max)) = repeated {
                ensure!(
                    !matches!(atom, Ast::Start | Ast::End),
                    "cannot repeat an anchor in log pattern"
                );
                if self.peek() == Some('?') {
                    self.pos += 1;
                }
                items.push(Ast::Repeat(Box::new(atom), min, max));
            } else {
                items.push(atom);
            }
        }
        Ok(Ast::Concat(items))
    }

    fn braces(&mut self) -> Result<Option<(usize, Option<usize>)>> {
        let rest: String = self.chars[self.pos + 1..].iter().collect();
        let Some(end) = rest.find('}') else {
            return Ok(None);
        };
        let body = &rest[..end];
        if body.is_empty() || !body.chars().all(|c| c.is_ascii_digit() || c == ',') {
            return Ok(None);
        }
        let (min, max) = if let Some((a, b)) = body.split_once(',') {
            let min: usize = a.parse().context("invalid repetition in log pattern")?;
            let max = if b.is_empty() {
                None
            } else {
                Some(b.parse().context("invalid repetition in log pattern")?)
            };
            (min, max)
        } else {
            let n = body.parse()?;
            (n, Some(n))
        };
        ensure!(
            min <= 100 && max.map(|m| m >= min && m <= 100).unwrap_or(true),
            "invalid or excessive repetition in log pattern"
        );
        self.pos += body.chars().count() + 2;
        Ok(Some((min, max)))
    }

    fn escape(&mut self) -> Result<Item> {
        let c = self.next().context("trailing escape in log pattern")?;
        Ok(match c {
            'd' => Item::Digit(false),
            'D' => Item::Digit(true),
            's' => Item::Space(false),
            'S' => Item::Space(true),
            'w' => Item::Word(false),
            'W' => Item::Word(true),
            't' => Item::Range('\t', '\t'),
            'n' => Item::Range('\n', '\n'),
            'r' => Item::Range('\r', '\r'),
            c if c.is_alphanumeric() => bail!("unsupported escape \\{c} in log pattern"),
            c => Item::Range(c, c),
        })
    }

    fn atom(&mut self, depth: usize) -> Result<Ast> {
        let c = self.next().context("unexpected end of log pattern")?;
        Ok(match c {
            '^' => Ast::Start,
            '$' => Ast::End,
            '.' => Ast::Char(Class::Any),
            '(' => {
                if self.peek() == Some('?') {
                    self.pos += 1;
                    ensure!(self.next() == Some(':'), "unsupported group in log pattern");
                }
                let inner = self.alt(depth + 1)?;
                ensure!(self.next() == Some(')'), "unclosed group in log pattern");
                inner
            }
            '[' => {
                let negated = if self.peek() == Some('^') {
                    self.pos += 1;
                    true
                } else {
                    false
                };
                let mut items = Vec::new();
                let mut first = true;
                loop {
                    let c = self
                        .next()
                        .context("unclosed character class in log pattern")?;
                    if c == ']' && !first {
                        break;
                    }
                    first = false;
                    let item = if c == '\\' {
                        self.escape()?
                    } else {
                        Item::Range(c, c)
                    };
                    if self.peek() == Some('-')
                        && self
                            .chars
                            .get(self.pos + 1)
                            .map(|c| *c != ']')
                            .unwrap_or(false)
                    {
                        self.pos += 1;
                        let end = self.next().context("invalid character range")?;
                        let end = if end == '\\' {
                            self.escape()?
                        } else {
                            Item::Range(end, end)
                        };
                        match (item, end) {
                            (Item::Range(a, _), Item::Range(b, _)) if a <= b => {
                                items.push(Item::Range(a, b))
                            }
                            _ => bail!("invalid character range in log pattern"),
                        }
                    } else {
                        items.push(item);
                    }
                }
                Ast::Char(Class::Set { negated, items })
            }
            '\\' => Ast::Char(Class::Set {
                negated: false,
                items: vec![self.escape()?],
            }),
            '*' | '+' | '?' => bail!("unexpected repetition in log pattern"),
            c => Ast::Char(Class::Literal(c)),
        })
    }
}

impl Pattern {
    pub fn new(pattern: &str) -> Result<Self> {
        ensure!(!pattern.is_empty(), "log pattern must not be empty");
        ensure!(pattern.len() <= 512, "log pattern exceeds 512 bytes");
        let mut p = Parser {
            chars: pattern.chars().collect(),
            pos: 0,
        };
        let ast = p.alt(0)?;
        ensure!(p.pos == p.chars.len(), "unexpected ')' in log pattern");
        let mut out = Self {
            inst: vec![Inst::Accept],
            entry: 0,
        };
        out.entry = out.compile(&ast, 0)?;
        Ok(out)
    }

    fn add(&mut self, i: Inst) -> Result<usize> {
        ensure!(self.inst.len() < 4000, "log pattern is too complex");
        self.inst.push(i);
        Ok(self.inst.len() - 1)
    }

    fn compile(&mut self, ast: &Ast, next: usize) -> Result<usize> {
        match ast {
            Ast::Char(c) => self.add(Inst::Consume(c.clone(), next)),
            Ast::Start => self.add(Inst::Start(next)),
            Ast::End => self.add(Inst::End(next)),
            Ast::Concat(items) => {
                let mut n = next;
                for item in items.iter().rev() {
                    n = self.compile(item, n)?;
                }
                Ok(n)
            }
            Ast::Alt(items) => {
                let mut n = self.compile(&items[items.len() - 1], next)?;
                for item in items[..items.len() - 1].iter().rev() {
                    let a = self.compile(item, next)?;
                    n = self.add(Inst::Split(a, n))?;
                }
                Ok(n)
            }
            Ast::Repeat(inner, min, max) => {
                let mut n = next;
                match max {
                    None => {
                        let split = self.add(Inst::Accept)?;
                        let body = self.compile(inner, split)?;
                        self.inst[split] = Inst::Split(body, next);
                        n = split;
                    }
                    Some(max) => {
                        for _ in *min..*max {
                            let body = self.compile(inner, n)?;
                            n = self.add(Inst::Split(body, next))?;
                        }
                    }
                }
                for _ in 0..*min {
                    n = self.compile(inner, n)?;
                }
                Ok(n)
            }
        }
    }

    fn closure(
        &self,
        stack: &mut Vec<usize>,
        out: &mut Vec<usize>,
        seen: &mut [bool],
        pos: usize,
        len: usize,
    ) -> bool {
        while let Some(i) = stack.pop() {
            if seen[i] {
                continue;
            }
            seen[i] = true;
            match &self.inst[i] {
                Inst::Consume(_, _) => out.push(i),
                Inst::Split(a, b) => {
                    stack.push(*b);
                    stack.push(*a);
                }
                Inst::Start(n) => {
                    if pos == 0 {
                        stack.push(*n);
                    }
                }
                Inst::End(n) => {
                    if pos == len {
                        stack.push(*n);
                    }
                }
                Inst::Accept => return true,
            }
        }
        false
    }

    pub fn is_match(&self, text: &str) -> bool {
        let chars: Vec<char> = text.chars().collect();
        let mut current: Vec<usize> = Vec::new();
        for pos in 0..=chars.len() {
            let mut seen = vec![false; self.inst.len()];
            let mut active = Vec::new();
            let mut stack = current;
            stack.push(self.entry);
            if self.closure(&mut stack, &mut active, &mut seen, pos, chars.len()) {
                return true;
            }
            if pos == chars.len() {
                break;
            }
            current = active
                .into_iter()
                .filter_map(|i| match &self.inst[i] {
                    Inst::Consume(c, n) if c.matches(chars[pos]) => Some(*n),
                    _ => None,
                })
                .collect();
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_supported_patterns() {
        let p = Pattern::new(r"^\d{4}-\d{2}-\d{2} (INFO|ERROR)").unwrap();
        assert!(p.is_match("2026-12-28 ERROR failed"));
        assert!(!p.is_match("  at main"));
        assert!(Pattern::new(r"^\s+at |^Caused by:")
            .unwrap()
            .is_match("\tat x"));
        assert!(Pattern::new("end$").unwrap().is_match("the end"));
        assert!(Pattern::new("(").is_err());
    }
}
