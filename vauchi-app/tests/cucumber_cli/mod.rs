// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Command line of the cucumber runner (`cucumber_tests`).

use cucumber::cli::{Empty, Opts, Parser as _};

pub type RunnerOpts = Opts<
    cucumber::parser::basic::Cli,
    cucumber::runner::basic::Cli,
    cucumber::writer::basic::Cli,
    Empty,
>;

pub enum Invocation {
    Run(Box<RunnerOpts>),
    TestNameFilter(String),
}

pub struct CliExit {
    pub message: String,
    pub code: i32,
}

/// `cargo test <name>` hands every target libtest's test-name filter as the
/// first argument. The cucumber options all start with `-` and their values
/// follow their flag, so a first argument without one is that filter. Naming
/// `clap` here to declare it as a positional would add a direct dependency.
pub fn parse_from<'a>(args: impl IntoIterator<Item = &'a str>) -> Result<Invocation, CliExit> {
    let args: Vec<&str> = args.into_iter().collect();
    if let Some(name) = args.get(1).filter(|arg| !arg.starts_with('-')) {
        return Ok(Invocation::TestNameFilter((*name).to_owned()));
    }
    RunnerOpts::try_parse_from(args)
        .map(|opts| Invocation::Run(Box::new(opts)))
        .map_err(|error| CliExit {
            message: error.render().to_string(),
            code: error.exit_code(),
        })
}
