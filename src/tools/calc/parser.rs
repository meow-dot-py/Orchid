//! Recursive-descent parser producing the calc AST.

use super::lexer::Token;
use num_bigint::BigInt;

#[derive(Debug, Clone)]
pub(crate) enum Expr {
    NumInt(BigInt),
    NumFloat(f64),
    #[allow(dead_code)]
    Str(String),
    Ident(String),
    Unary {
        op: char,
        expr: Box<Expr>,
    },
    Bin {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Call {
        name: String,
        args: Vec<CallArg>,
    },
    List(Vec<Expr>),
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    FloorDiv,
    Mod,
    Pow,
}

#[derive(Debug, Clone)]
pub(crate) enum CallArg {
    Pos(Expr),
    Kw(String, Expr),
}

pub(crate) struct Parser {
    pub(crate) tokens: Vec<Token>,
    pub(crate) pos: usize,
}

impl Parser {
    pub(crate) fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    pub(crate) fn next(&mut self) -> Option<Token> {
        if self.pos < self.tokens.len() {
            let t = self.tokens[self.pos].clone();
            self.pos += 1;
            Some(t)
        } else {
            None
        }
    }

    pub(crate) fn parse_expr(&mut self) -> Result<Expr, String> {
        self.parse_add()
    }

    pub(crate) fn parse_add(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_mul()?;
        while let Some(tok) = self.peek() {
            let op = match tok {
                Token::Plus => BinOp::Add,
                Token::Minus => BinOp::Sub,
                _ => break,
            };
            self.next();
            let right = self.parse_mul()?;
            left = Expr::Bin {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    pub(crate) fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_unary()?;
        while let Some(tok) = self.peek() {
            let op = match tok {
                Token::Star => BinOp::Mul,
                Token::Slash => BinOp::Div,
                Token::SlashSlash => BinOp::FloorDiv,
                Token::Percent => BinOp::Mod,
                _ => break,
            };
            self.next();
            let right = self.parse_unary()?;
            left = Expr::Bin {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    pub(crate) fn parse_unary(&mut self) -> Result<Expr, String> {
        match self.peek() {
            Some(Token::Plus) => {
                self.next();
                Ok(Expr::Unary {
                    op: '+',
                    expr: Box::new(self.parse_unary()?),
                })
            }
            Some(Token::Minus) => {
                self.next();
                Ok(Expr::Unary {
                    op: '-',
                    expr: Box::new(self.parse_unary()?),
                })
            }
            _ => self.parse_pow(),
        }
    }

    pub(crate) fn parse_pow(&mut self) -> Result<Expr, String> {
        let base = self.parse_primary()?;
        if matches!(self.peek(), Some(Token::Power)) {
            self.next();
            let exp = self.parse_unary()?;
            Ok(Expr::Bin {
                op: BinOp::Pow,
                left: Box::new(base),
                right: Box::new(exp),
            })
        } else {
            Ok(base)
        }
    }

    pub(crate) fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.next() {
            Some(Token::Int(s)) => {
                let n = s
                    .parse::<BigInt>()
                    .map_err(|_| format!("Invalid integer: {s}"))?;
                Ok(Expr::NumInt(n))
            }
            Some(Token::Float(s)) => {
                let f = s
                    .parse::<f64>()
                    .map_err(|_| format!("Invalid float: {s}"))?;
                Ok(Expr::NumFloat(f))
            }
            Some(Token::Str(s)) => Ok(Expr::Str(s)),
            Some(Token::Ident(name)) => {
                if matches!(self.peek(), Some(Token::LParen)) {
                    self.next();
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Token::RParen)) {
                        loop {
                            if let (Some(Token::Ident(kw)), Some(Token::Eq)) =
                                (self.tokens.get(self.pos), self.tokens.get(self.pos + 1))
                            {
                                let kw_name = kw.clone();
                                self.pos += 2;
                                let val = self.parse_expr()?;
                                args.push(CallArg::Kw(kw_name, val));
                            } else {
                                let val = self.parse_expr()?;
                                args.push(CallArg::Pos(val));
                            }
                            match self.peek() {
                                Some(Token::Comma) => {
                                    self.next();
                                    if matches!(self.peek(), Some(Token::RParen)) {
                                        break;
                                    }
                                }
                                Some(Token::RParen) => break,
                                _ => return Err("Expected ',' or ')' in function call".to_string()),
                            }
                        }
                    }
                    self.next();
                    Ok(Expr::Call { name, args })
                } else {
                    Ok(Expr::Ident(name))
                }
            }
            Some(Token::LParen) => {
                if matches!(self.peek(), Some(Token::RParen)) {
                    self.next();
                    return Ok(Expr::List(Vec::new()));
                }
                let first = self.parse_expr()?;
                if matches!(self.peek(), Some(Token::Comma)) {
                    let mut items = vec![first];
                    while matches!(self.peek(), Some(Token::Comma)) {
                        self.next();
                        if matches!(self.peek(), Some(Token::RParen)) {
                            break;
                        }
                        items.push(self.parse_expr()?);
                    }
                    if !matches!(self.next(), Some(Token::RParen)) {
                        return Err("Expected ')'".to_string());
                    }
                    Ok(Expr::List(items))
                } else {
                    if !matches!(self.next(), Some(Token::RParen)) {
                        return Err("Expected ')'".to_string());
                    }
                    Ok(first)
                }
            }
            Some(Token::LBracket) => {
                let mut items = Vec::new();
                if !matches!(self.peek(), Some(Token::RBracket)) {
                    loop {
                        items.push(self.parse_expr()?);
                        match self.peek() {
                            Some(Token::Comma) => {
                                self.next();
                                if matches!(self.peek(), Some(Token::RBracket)) {
                                    break;
                                }
                            }
                            Some(Token::RBracket) => break,
                            _ => return Err("Expected ',' or ']' in list".to_string()),
                        }
                    }
                }
                self.next();
                Ok(Expr::List(items))
            }
            _ => Err("Unexpected token in calc expression".to_string()),
        }
    }
}
