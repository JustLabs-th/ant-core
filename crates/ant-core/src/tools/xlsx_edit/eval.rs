//! Calculates the formulas written by `xlsx_edit`, so the file holds a result
//! next to each formula and a reader that does not calculate (`read_file`, a
//! preview) sees a value. It covers plain arithmetic, comparisons, cells and
//! ranges on the same sheet, and SUM, AVERAGE, MIN, MAX, COUNT, PRODUCT,
//! ROUND, ABS, SQRT, INT and IF. A formula it can't calculate (other sheets,
//! text, other functions, errors) gets no result; Excel calculates every
//! formula when the file is opened anyway.

use std::collections::{HashMap, HashSet};

use quick_xml::Reader;
use quick_xml::events::Event;

use super::{Cell, Grid, attr, is, parse_ref};

/// Largest range a function will walk.
const MAX_RANGE_CELLS: u64 = 250_000;

/// What a sheet already holds at a cell, as far as a calculation needs it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Known {
    Num(f64),
    Text,
    /// A formula without a stored result, or an error value.
    Unknown,
}

/// Cells of a worksheet by (column, row).
pub(super) type Existing = HashMap<(u32, u32), Known>;

/// A cell being read: address, type, whether it has a formula, and its value.
type Reading = ((u32, u32), String, bool, Option<String>);

/// Reads what the worksheet XML holds, for formulas that point at it.
pub(super) fn known_cells(xml: &str) -> Existing {
    let mut out = Existing::new();
    let mut r = Reader::from_str(xml);
    // The cell being read: address, type, whether it has a formula, its value.
    let mut cell: Option<Reading> = None;
    let mut in_v = false;
    while let Ok(ev) = r.read_event() {
        match ev {
            Event::Eof => break,
            Event::Start(e) if is(&e, "c") => {
                cell = attr(&e, "r").and_then(|a| parse_ref(&a)).map(|at| (at, attr(&e, "t").unwrap_or_default(), false, None));
            }
            Event::Start(e) | Event::Empty(e) if is(&e, "f") => {
                if let Some(c) = cell.as_mut() {
                    c.2 = true;
                }
            }
            Event::Start(e) if is(&e, "v") => in_v = cell.is_some(),
            Event::Text(t) if in_v => {
                if let (Some(c), Ok(s)) = (cell.as_mut(), t.decode()) {
                    c.3 = Some(s.trim().to_owned());
                }
            }
            Event::End(e) if e.local_name().as_ref() == b"v" => in_v = false,
            Event::End(e) if e.local_name().as_ref() == b"c" => {
                if let Some((at, t, has_f, v)) = cell.take() {
                    let known = match (t.as_str(), v) {
                        ("s" | "str" | "inlineStr", _) => Some(Known::Text),
                        ("e", _) => Some(Known::Unknown),
                        (_, Some(v)) => Some(v.parse::<f64>().map_or(Known::Unknown, Known::Num)),
                        (_, None) if has_f => Some(Known::Unknown),
                        _ => None,
                    };
                    if let Some(k) = known {
                        out.insert(at, k);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Stores a result in every formula of `grid` that can be calculated; returns how many got one.
pub(super) fn fill(grid: &mut Grid, existing: &Existing) -> usize {
    let formulas: Vec<(u32, u32, String)> = grid
        .iter()
        .flat_map(|(row, cells)| {
            cells.iter().filter_map(move |(col, c)| match c {
                Cell::Formula(f, _) => Some((*col, *row, f.clone())),
                _ => None,
            })
        })
        .collect();
    let mut ctx = Ctx { grid, existing, memo: HashMap::new(), active: HashSet::new() };
    let results: Vec<(u32, u32, Option<f64>)> = formulas.iter().map(|(c, r, f)| (*c, *r, ctx.formula(*c, *r, f).ok())).collect();
    let mut stored = 0;
    for (c, r, v) in results {
        if let Some(Cell::Formula(_, slot)) = grid.get_mut(&r).and_then(|m| m.get_mut(&c)) {
            *slot = v;
            stored += usize::from(v.is_some());
        }
    }
    stored
}

#[derive(Debug, Clone, Copy)]
enum Cv {
    Num(f64),
    Text,
    Empty,
}

struct Ctx<'a> {
    grid: &'a Grid,
    existing: &'a Existing,
    memo: HashMap<(u32, u32), Option<f64>>,
    active: HashSet<(u32, u32)>,
}

impl Ctx<'_> {
    fn cell(&mut self, c: u32, r: u32) -> Result<Cv, ()> {
        if let Some(cell) = self.grid.get(&r).and_then(|m| m.get(&c)) {
            return match cell {
                Cell::Clear => Ok(Cv::Empty),
                Cell::Text(_) => Ok(Cv::Text),
                Cell::Number(n) => n.parse().map(Cv::Num).map_err(|_| ()),
                Cell::Bool(b) => Ok(Cv::Num(f64::from(u8::from(*b)))),
                Cell::Formula(f, _) => {
                    let f = f.clone();
                    self.formula(c, r, &f).map(Cv::Num)
                }
            };
        }
        match self.existing.get(&(c, r)) {
            None => Ok(Cv::Empty),
            Some(Known::Num(n)) => Ok(Cv::Num(*n)),
            Some(Known::Text) => Ok(Cv::Text),
            Some(Known::Unknown) => Err(()),
        }
    }

    fn formula(&mut self, c: u32, r: u32, text: &str) -> Result<f64, ()> {
        if let Some(m) = self.memo.get(&(c, r)) {
            return m.ok_or(());
        }
        if !self.active.insert((c, r)) {
            return Err(()); // a circular reference
        }
        let out = tokens(text).and_then(|t| {
            let mut p = Parser { t, i: 0, ctx: self };
            let v = p.compare()?;
            if p.i != p.t.len() {
                return Err(());
            }
            p.num(v)
        });
        self.active.remove(&(c, r));
        let out = out.and_then(|n| if n.is_finite() { Ok(if n == 0.0 { 0.0 } else { n }) } else { Err(()) });
        self.memo.insert((c, r), out.ok());
        out
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Name(String),
    Op(&'static str),
}

fn tokens(s: &str) -> Result<Vec<Tok>, ()> {
    let c: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() {
            i += 1;
        } else if ch.is_ascii_digit() || ch == '.' {
            let start = i;
            while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
                i += 1;
            }
            if i < c.len() && (c[i] == 'e' || c[i] == 'E') {
                let mut j = i + 1;
                if j < c.len() && (c[j] == '+' || c[j] == '-') {
                    j += 1;
                }
                if j < c.len() && c[j].is_ascii_digit() {
                    while j < c.len() && c[j].is_ascii_digit() {
                        j += 1;
                    }
                    i = j;
                }
            }
            out.push(Tok::Num(c[start..i].iter().collect::<String>().parse().map_err(|_| ())?));
        } else if ch.is_ascii_alphabetic() || ch == '$' || ch == '_' {
            let start = i;
            while i < c.len() && (c[i].is_ascii_alphanumeric() || matches!(c[i], '$' | '_' | '.')) {
                i += 1;
            }
            out.push(Tok::Name(c[start..i].iter().collect()));
        } else {
            let two: String = c[i..(i + 2).min(c.len())].iter().collect();
            let op = match two.as_str() {
                "<=" => Some("<="),
                ">=" => Some(">="),
                "<>" => Some("<>"),
                _ => None,
            };
            if let Some(op) = op {
                out.push(Tok::Op(op));
                i += 2;
                continue;
            }
            let op = match ch {
                '+' => "+",
                '-' => "-",
                '*' => "*",
                '/' => "/",
                '^' => "^",
                '(' => "(",
                ')' => ")",
                ',' => ",",
                ':' => ":",
                '%' => "%",
                '=' => "=",
                '<' => "<",
                '>' => ">",
                _ => return Err(()),
            };
            out.push(Tok::Op(op));
            i += 1;
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy)]
enum V {
    N(f64),
    /// A range as (first column, first row, last column, last row).
    R(u32, u32, u32, u32),
}

struct Parser<'a, 'b> {
    t: Vec<Tok>,
    i: usize,
    ctx: &'a mut Ctx<'b>,
}

impl Parser<'_, '_> {
    fn peek_op(&self) -> Option<&'static str> {
        match self.t.get(self.i) {
            Some(Tok::Op(o)) => Some(*o),
            _ => None,
        }
    }

    fn eat(&mut self, op: &str) -> bool {
        if self.peek_op() == Some(op) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    /// A value as a number: a single cell is read, a bigger range is an error.
    fn num(&mut self, v: V) -> Result<f64, ()> {
        match v {
            V::N(n) => Ok(n),
            V::R(c1, r1, c2, r2) if c1 == c2 && r1 == r2 => match self.ctx.cell(c1, r1)? {
                Cv::Num(n) => Ok(n),
                Cv::Empty => Ok(0.0),
                Cv::Text => Err(()),
            },
            V::R(..) => Err(()),
        }
    }

    fn compare(&mut self) -> Result<V, ()> {
        let left = self.add()?;
        let Some(op) = self.peek_op().filter(|o| matches!(*o, "=" | "<>" | "<" | ">" | "<=" | ">=")) else { return Ok(left) };
        self.i += 1;
        let (a, b) = (self.num(left)?, {
            let right = self.add()?;
            self.num(right)?
        });
        let yes = match op {
            "=" => a == b,
            "<>" => a != b,
            "<" => a < b,
            ">" => a > b,
            "<=" => a <= b,
            _ => a >= b,
        };
        Ok(V::N(f64::from(u8::from(yes))))
    }

    fn add(&mut self) -> Result<V, ()> {
        let mut left = self.mul()?;
        while let Some(op) = self.peek_op().filter(|o| matches!(*o, "+" | "-")) {
            self.i += 1;
            let a = self.num(left)?;
            let right = self.mul()?;
            let b = self.num(right)?;
            left = V::N(if op == "+" { a + b } else { a - b });
        }
        Ok(left)
    }

    fn mul(&mut self) -> Result<V, ()> {
        let mut left = self.power()?;
        while let Some(op) = self.peek_op().filter(|o| matches!(*o, "*" | "/")) {
            self.i += 1;
            let a = self.num(left)?;
            let right = self.power()?;
            let b = self.num(right)?;
            if op == "/" && b == 0.0 {
                return Err(());
            }
            left = V::N(if op == "*" { a * b } else { a / b });
        }
        Ok(left)
    }

    fn power(&mut self) -> Result<V, ()> {
        let mut left = self.unary()?;
        while self.eat("^") {
            let a = self.num(left)?;
            let right = self.unary()?;
            let b = self.num(right)?;
            left = V::N(a.powf(b));
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<V, ()> {
        if self.eat("-") {
            let v = self.unary()?;
            return Ok(V::N(-self.num(v)?));
        }
        if self.eat("+") {
            return self.unary();
        }
        let mut v = self.primary()?;
        while self.eat("%") {
            v = V::N(self.num(v)? / 100.0);
        }
        Ok(v)
    }

    fn primary(&mut self) -> Result<V, ()> {
        let tok = self.t.get(self.i).cloned().ok_or(())?;
        self.i += 1;
        match tok {
            Tok::Num(n) => Ok(V::N(n)),
            Tok::Op("(") => {
                let v = self.compare()?;
                if !self.eat(")") {
                    return Err(());
                }
                Ok(v)
            }
            Tok::Name(name) if self.peek_op() == Some("(") => {
                self.i += 1;
                let mut args = Vec::new();
                if !self.eat(")") {
                    loop {
                        args.push(self.compare()?);
                        if self.eat(")") {
                            break;
                        }
                        if !self.eat(",") {
                            return Err(());
                        }
                    }
                }
                self.call(&name.to_ascii_uppercase(), &args)
            }
            Tok::Name(name) => {
                match name.to_ascii_uppercase().as_str() {
                    "TRUE" => return Ok(V::N(1.0)),
                    "FALSE" => return Ok(V::N(0.0)),
                    _ => {}
                }
                let (c1, r1) = parse_ref(&name).ok_or(())?;
                if self.eat(":") {
                    let Some(Tok::Name(end)) = self.t.get(self.i).cloned() else { return Err(()) };
                    self.i += 1;
                    let (c2, r2) = parse_ref(&end).ok_or(())?;
                    return Ok(V::R(c1.min(c2), r1.min(r2), c1.max(c2), r1.max(r2)));
                }
                Ok(V::R(c1, r1, c1, r1))
            }
            Tok::Op(_) => Err(()),
        }
    }

    /// The numbers in the arguments: values as they are, cells and ranges
    /// without their text and empty cells.
    fn numbers(&mut self, args: &[V]) -> Result<Vec<f64>, ()> {
        let mut out = Vec::new();
        for a in args {
            match *a {
                V::N(n) => out.push(n),
                V::R(c1, r1, c2, r2) => {
                    if u64::from(c2 - c1 + 1) * u64::from(r2 - r1 + 1) > MAX_RANGE_CELLS {
                        return Err(());
                    }
                    for r in r1..=r2 {
                        for c in c1..=c2 {
                            if let Cv::Num(n) = self.ctx.cell(c, r)? {
                                out.push(n);
                            }
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    fn call(&mut self, name: &str, args: &[V]) -> Result<V, ()> {
        let one = |s: &mut Self| -> Result<f64, ()> {
            match args {
                [a] => s.num(*a),
                _ => Err(()),
            }
        };
        let n = match name {
            "SUM" => self.numbers(args)?.iter().sum(),
            "PRODUCT" => {
                let v = self.numbers(args)?;
                if v.is_empty() { 0.0 } else { v.iter().product() }
            }
            "COUNT" => self.numbers(args)?.len() as f64,
            "AVERAGE" => {
                let v = self.numbers(args)?;
                if v.is_empty() {
                    return Err(());
                }
                v.iter().sum::<f64>() / v.len() as f64
            }
            "MIN" => self.numbers(args)?.into_iter().fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.min(x)))).unwrap_or(0.0),
            "MAX" => self.numbers(args)?.into_iter().fold(None, |m: Option<f64>, x| Some(m.map_or(x, |m| m.max(x)))).unwrap_or(0.0),
            "ABS" => one(self)?.abs(),
            "INT" => one(self)?.floor(),
            "SQRT" => {
                let x = one(self)?;
                if x < 0.0 {
                    return Err(());
                }
                x.sqrt()
            }
            "ROUND" => match args {
                [x, d] => {
                    let (x, d) = (self.num(*x)?, self.num(*d)?.trunc());
                    if !(-15.0..=15.0).contains(&d) {
                        return Err(());
                    }
                    let k = 10f64.powi(d as i32);
                    (x * k).round() / k
                }
                _ => return Err(()),
            },
            "IF" => match args {
                [c, a] | [c, a, _] => {
                    if self.num(*c)? != 0.0 {
                        self.num(*a)?
                    } else if let [_, _, b] = args {
                        self.num(*b)?
                    } else {
                        0.0
                    }
                }
                _ => return Err(()),
            },
            _ => return Err(()),
        };
        Ok(V::N(n))
    }
}
