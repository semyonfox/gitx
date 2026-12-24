//! Which program unpacks npm packages. All of them give the same files, so
//! this is only about speed.

use crate::{
    contract::{Stop, StopCode},
    error::Result,
    toolchain,
};

use super::home::Home;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Npm,
    Bun,
    Pnpm,
}

impl Engine {
    pub const ALL: [Self; 3] = [Self::Npm, Self::Bun, Self::Pnpm];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Bun => "bun",
            Self::Pnpm => "pnpm",
        }
    }

    pub fn parse(name: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|engine| engine.as_str() == name)
            .ok_or_else(|| {
                Stop::new(
                    StopCode::NotFound,
                    format!("`{name}` is not an engine. Use npm, bun or pnpm"),
                )
                .into()
            })
    }
}

pub fn any() -> bool {
    Engine::ALL
        .into_iter()
        .any(|engine| toolchain::exists_on_path(engine.as_str()))
}

/// Engines that fit, best first. The others are there for when one fails.
pub fn candidates(asked: Option<&str>) -> Result<Vec<Engine>> {
    if let Some(asked) = asked {
        return Engine::parse(asked).map(|engine| vec![engine]);
    }
    let mut engines: Vec<Engine> = Engine::ALL
        .into_iter()
        .filter(|engine| toolchain::exists_on_path(engine.as_str()))
        .collect();
    if engines.len() > 1
        && let Some(fastest) = super::npm::timing::choice(&Home::open()?, &engines)
    {
        engines.sort_by_key(|engine| *engine != fastest);
    }
    Ok(engines)
}
