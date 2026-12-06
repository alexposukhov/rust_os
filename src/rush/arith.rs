//! Integer arithmetic for `$(( ... ))`.
//! Operators (low to high precedence): `||`  `&&`  `== !=`  `< <= > >=`
//! `+ -`  `* / %`  unary `- + !`  and parentheses. Variables may be written
//! with or without `$`; unset or non-numeric variables count as 0.

use crate::shell::Shell;
use alloc::vec::Vec;

struct Parser<'a> {
    c: Vec<char>,
    pos: usize,
    sh: &'a Shell,
}

pub fn evaluate(expr: &str, sh: &Shell) -> Result<i64, &'static str> {
    let mut p = Parser { c: expr.chars().collect(), pos: 0, sh };
    let value = p.orExpr()?;
    p.skipSpace();
    if p.pos < p.c.len() {
        return Err("syntax error in expression");
    }
    Ok(value)
}

impl<'a> Parser<'a> {
    fn skipSpace(&mut self) {
        while self.pos < self.c.len() && self.c[self.pos].is_whitespace() {
            self.pos += 1;
        }
    }

    /// Consumes `op` if it is next (after whitespace).
    fn eat(&mut self, op: &str) -> bool {
        self.skipSpace();
        let n = op.chars().count();
        if self.pos + n <= self.c.len() && self.c[self.pos..self.pos + n].iter().copied().eq(op.chars()) {
            self.pos += n;
            true
        } else {
            false
        }
    }

    fn orExpr(&mut self) -> Result<i64, &'static str> {
        let mut l = self.andExpr()?;
        while self.eat("||") {
            let r = self.andExpr()?;
            l = ((l != 0) || (r != 0)) as i64;
        }
        Ok(l)
    }

    fn andExpr(&mut self) -> Result<i64, &'static str> {
        let mut l = self.equality()?;
        while self.eat("&&") {
            let r = self.equality()?;
            l = ((l != 0) && (r != 0)) as i64;
        }
        Ok(l)
    }

    fn equality(&mut self) -> Result<i64, &'static str> {
        let mut l = self.relational()?;
        loop {
            if self.eat("==") {
                let r = self.relational()?;
                l = (l == r) as i64;
            } else if self.eat("!=") {
                let r = self.relational()?;
                l = (l != r) as i64;
            } else {
                return Ok(l);
            }
        }
    }

    fn relational(&mut self) -> Result<i64, &'static str> {
        let mut l = self.additive()?;
        loop {
            if self.eat("<=") {
                let r = self.additive()?;
                l = (l <= r) as i64;
            } else if self.eat(">=") {
                let r = self.additive()?;
                l = (l >= r) as i64;
            } else if self.eat("<") {
                let r = self.additive()?;
                l = (l < r) as i64;
            } else if self.eat(">") {
                let r = self.additive()?;
                l = (l > r) as i64;
            } else {
                return Ok(l);
            }
        }
    }

    fn additive(&mut self) -> Result<i64, &'static str> {
        let mut l = self.multiplicative()?;
        loop {
            if self.eat("+") {
                l = l.wrapping_add(self.multiplicative()?);
            } else if self.eat("-") {
                l = l.wrapping_sub(self.multiplicative()?);
            } else {
                return Ok(l);
            }
        }
    }

    fn multiplicative(&mut self) -> Result<i64, &'static str> {
        let mut l = self.unary()?;
        loop {
            if self.eat("*") {
                l = l.wrapping_mul(self.unary()?);
            } else if self.eat("/") {
                let r = self.unary()?;
                if r == 0 {
                    return Err("division by zero");
                }
                l = l.wrapping_div(r);
            } else if self.eat("%") {
                let r = self.unary()?;
                if r == 0 {
                    return Err("division by zero");
                }
                l = l.wrapping_rem(r);
            } else {
                return Ok(l);
            }
        }
    }

    fn unary(&mut self) -> Result<i64, &'static str> {
        if self.eat("-") {
            Ok(self.unary()?.wrapping_neg())
        } else if self.eat("+") {
            self.unary()
        } else if self.eat("!") {
            Ok((self.unary()? == 0) as i64)
        } else {
            self.primary()
        }
    }

    fn primary(&mut self) -> Result<i64, &'static str> {
        self.skipSpace();
        if self.eat("(") {
            let v = self.orExpr()?;
            if !self.eat(")") {
                return Err("missing ')'");
            }
            return Ok(v);
        }
        if self.pos >= self.c.len() {
            return Err("unexpected end of expression");
        }
        let ch = self.c[self.pos];
        if ch.is_ascii_digit() {
            let mut n: i64 = 0;
            while self.pos < self.c.len() && self.c[self.pos].is_ascii_digit() {
                let d = self.c[self.pos].to_digit(10).unwrap_or(0) as i64;
                n = n.wrapping_mul(10).wrapping_add(d);
                self.pos += 1;
            }
            return Ok(n);
        }
        if ch == '$' || ch.is_ascii_alphabetic() || ch == '_' {
            if ch == '$' {
                self.pos += 1;
            }
            let mut name = alloc::string::String::new();
            while self.pos < self.c.len() && (self.c[self.pos].is_ascii_alphanumeric() || self.c[self.pos] == '_') {
                name.push(self.c[self.pos]);
                self.pos += 1;
            }
            if name.is_empty() {
                return Err("syntax error in expression");
            }
            let text = self.sh.expandVar(&name).unwrap_or_default();
            return Ok(text.trim().parse::<i64>().unwrap_or(0));
        }
        Err("syntax error in expression")
    }
}
