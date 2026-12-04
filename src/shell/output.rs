use std::io::Write;

use tabled::builder::Builder;
use tabled::settings::peaker::PriorityMax;
use tabled::settings::{Modify, Padding, Style, Width, object::Rows};

use super::context::ExecutionContext;
use super::error::ShellError;
use super::terminal::sanitize;

pub trait ToTableRow {
    fn headers() -> &'static [&'static str];
    fn to_table_row(&self, tty: bool) -> Vec<String>;
    fn quiet_id(&self) -> &str;
}

pub fn render_list<T: ToTableRow>(ctx: &mut ExecutionContext, items: &[T]) -> Result<(), ShellError> {
    if ctx.quiet {
        for item in items {
            writeln!(ctx.out(), "{}", sanitize(item.quiet_id()))?;
        }
        return Ok(());
    }
    if items.is_empty() {
        return Ok(());
    }
    if !ctx.stdout_is_tty {
        for item in items {
            let cols: Vec<String> = item
                .to_table_row(false)
                .into_iter()
                .map(|c| sanitize(&c).into_owned())
                .collect();
            writeln!(ctx.out(), "{}", cols.join("\t"))?;
        }
        return Ok(());
    }

    let mut builder = Builder::default();
    builder.push_record(T::headers().iter().map(|h| h.to_uppercase()));
    for item in items {
        let row: Vec<String> = item
            .to_table_row(true)
            .into_iter()
            .map(|c| sanitize(&c).into_owned())
            .collect();
        builder.push_record(row);
    }

    let mut table = builder.build();
    table
        .with(Style::blank())
        .with(Padding::new(0, 3, 0, 0))
        .with(Modify::new(Rows::new(1..)).with(Width::truncate(64).suffix("...")))
        .with(Width::truncate(ctx.term_width).suffix("...").priority(PriorityMax::default()));

    writeln!(ctx.out(), "{table}")?;
    Ok(())
}
