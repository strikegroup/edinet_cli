// SPDX-FileCopyrightText: 2026 Strike Group Co., Ltd.
//
// SPDX-License-Identifier: Apache-2.0

use anyhow::Context;
use clap::ValueEnum;

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
pub enum SearchSortArg {
    SubmitDateDesc,
    SubmitDateAsc,
}

impl From<SearchSortArg> for crate::searcher::search_asr_documents::SearchSort {
    fn from(value: SearchSortArg) -> Self {
        match value {
            SearchSortArg::SubmitDateDesc => {
                crate::searcher::search_asr_documents::SearchSort::SubmitDateDesc
            }
            SearchSortArg::SubmitDateAsc => {
                crate::searcher::search_asr_documents::SearchSort::SubmitDateAsc
            }
        }
    }
}

#[derive(clap::Args, Debug)]
pub struct SearchArgs {
    #[arg(
        value_name = "QUERY",
        help = "提出者名、EDINET コード、証券コード、法人番号をまとめて検索します"
    )]
    pub query: Option<String>,
    #[arg(long, short = 'e', help = "EDINET コードで絞り込みます")]
    pub edinet_code: Option<String>,
    #[arg(
        long,
        short = 's',
        help = "証券コードで絞り込みます（4 桁または 5 桁）"
    )]
    pub sec_code: Option<String>,
    #[arg(
        long = "company",
        short = 'c',
        value_name = "COMPANY",
        help = "会社名または提出者名で絞り込みます"
    )]
    pub filer_name: Option<String>,
    #[arg(long, short = 'n', help = "法人番号で絞り込みます")]
    pub jcn: Option<String>,
    #[arg(
        long = "date",
        short = 'd',
        value_name = "DATE",
        help = "提出日を指定します（YYYY-MM-DD、`--from`・`--to` と併用不可）"
    )]
    pub submitted_date: Option<String>,
    #[arg(
        long = "from",
        short = 'f',
        value_name = "DATE",
        help = "提出日の開始日を指定します（YYYY-MM-DD）"
    )]
    pub submitted_from: Option<String>,
    #[arg(
        long = "to",
        short = 't',
        value_name = "DATE",
        help = "提出日の終了日を指定します（YYYY-MM-DD）"
    )]
    pub submitted_to: Option<String>,
    #[arg(
        long = "year",
        short = 'y',
        value_name = "YEAR",
        conflicts_with_all = ["submitted_date", "submitted_from", "submitted_to"],
        help = "提出年で絞り込みます（4 桁の西暦）"
    )]
    pub submitted_year: Option<crate::submission_year::SubmissionYear>,
    #[arg(
        long,
        short = 'l',
        default_value_t = 0,
        help = "1 ページあたりの表示件数を指定します（0 は全件表示）"
    )]
    pub limit: u32,
    #[arg(
        long,
        short = 'p',
        default_value_t = 1,
        help = "表示するページ番号を指定します"
    )]
    pub page: u32,
    #[arg(long, short = 'o', value_enum, default_value_t = SearchSortArg::SubmitDateDesc, help = "検索結果の並び順を指定します")]
    pub sort: SearchSortArg,
    #[arg(long, short = 'j', help = "検索結果を JSON 形式で出力します")]
    pub json: bool,
}

#[tracing::instrument(level = "trace", name = "command.search", skip_all)]
pub async fn run(args: SearchArgs) -> anyhow::Result<()> {
    let (condition, output_json) = build_search_condition(args)?;

    let db = crate::store::open_db::open_db_connection().await?;
    let metadatas =
        crate::searcher::search_asr_documents::search_asr_document_metadatas(&db, &condition)
            .await?;

    match output_json {
        true => {
            let output = crate::searcher::output::search_command_output::SearchCommandOutput::new(
                &metadatas,
            );

            println!("{}", serde_json::to_string_pretty(&output)?);
        }
        false => {
            let output =
                crate::searcher::output::search_command_output_table::SearchCommandOutputTable::new(
                    &metadatas,
                );

            println!("{}", output);
        }
    }

    Ok(())
}

fn build_search_condition(
    args: SearchArgs,
) -> anyhow::Result<(crate::searcher::search_asr_documents::SearchCondition, bool)> {
    if args.submitted_year.is_some()
        && (args.submitted_date.is_some()
            || args.submitted_from.is_some()
            || args.submitted_to.is_some())
    {
        return Err(anyhow::anyhow!(
            "--year cannot be combined with --date, --from, or --to"
        ));
    }
    let submitted_date = parse_optional_date(args.submitted_date)?;
    let submitted_from = parse_optional_date(args.submitted_from)?;
    let submitted_to = parse_optional_date(args.submitted_to)?;

    if args.limit > 100 {
        return Err(anyhow::anyhow!(
            "--limit must be between 0 and 100; 0 means no limit"
        ));
    }
    if args.page == 0 {
        return Err(anyhow::anyhow!("--page must be 1 or greater"));
    }
    if submitted_date.is_some() && (submitted_from.is_some() || submitted_to.is_some()) {
        return Err(anyhow::anyhow!(
            "--date cannot be combined with --from or --to"
        ));
    }
    if let (Some(from), Some(to)) = (&submitted_from, &submitted_to) {
        if from > to {
            return Err(anyhow::anyhow!(
                "--from must be earlier than or equal to --to"
            ));
        }
    }

    let limit = if args.limit == 0 {
        None
    } else {
        Some(u64::from(args.limit))
    };
    let offset = limit.map_or(0, |limit| u64::from(args.page - 1) * limit);
    let query = non_empty(args.query);

    Ok((
        crate::searcher::search_asr_documents::SearchCondition {
            query: query.clone(),
            query_sec_code: query.as_deref().and_then(|sec_code| {
                crate::searcher::search_asr_documents::SecCode::new(sec_code).ok()
            }),
            edinet_code: non_empty(args.edinet_code),
            sec_code: non_empty(args.sec_code)
                .map(|sec_code| crate::searcher::search_asr_documents::SecCode::new(&sec_code))
                .transpose()?,
            jcn: non_empty(args.jcn),
            filer_name: non_empty(args.filer_name),
            submitted_date,
            submitted_from,
            submitted_to,
            submitted_year: args.submitted_year.map(|year| year.get()),
            limit,
            offset,
            sort: args.sort.into(),
        },
        args.json,
    ))
}

fn parse_date(date: &str) -> anyhow::Result<chrono::NaiveDate> {
    chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
        .with_context(|| format!("failed to parse date: {}", date))
}

/// Parses an optional date and returns it normalized to `YYYY-MM-DD`,
/// so non-zero-padded input like `2026-1-5` matches stored date strings.
fn parse_optional_date(date: Option<String>) -> anyhow::Result<Option<String>> {
    let Some(date) = date else {
        return Ok(None);
    };
    let parsed = parse_date(&date)?;
    Ok(Some(parsed.format("%Y-%m-%d").to_string()))
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let value = value.trim();
        if value.is_empty() {
            None
        } else {
            Some(value.to_owned())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{SearchArgs, SearchSortArg, build_search_condition};

    fn search_args(query: Option<&str>, sec_code: Option<&str>) -> SearchArgs {
        SearchArgs {
            query: query.map(str::to_owned),
            edinet_code: None,
            sec_code: sec_code.map(str::to_owned),
            filer_name: None,
            jcn: None,
            submitted_date: None,
            submitted_from: None,
            submitted_to: None,
            submitted_year: None,
            limit: 0,
            page: 1,
            sort: SearchSortArg::SubmitDateDesc,
            json: false,
        }
    }

    #[test]
    fn フリーワードは文字列検索を維持し証券コードと解釈できる場合だけ併用する() -> anyhow::Result<()>
    {
        let (condition, _) = build_search_condition(search_args(Some("ストライク"), None))?;

        assert_eq!(condition.query.as_deref(), Some("ストライク"));
        assert_eq!(condition.query_sec_code, None);

        let (condition, _) = build_search_condition(search_args(Some("7203"), None))?;
        assert_eq!(
            condition.query_sec_code.as_ref().map(|code| code.as_str()),
            Some("72030")
        );
        Ok(())
    }

    #[test]
    fn 明示した証券コードはedinet形式へ揃え不正な形式を拒否する() -> anyhow::Result<()> {
        let (condition, _) = build_search_condition(search_args(None, Some("130A")))?;

        assert_eq!(
            condition.sec_code.as_ref().map(|code| code.as_str()),
            Some("130A0")
        );
        let result = build_search_condition(search_args(None, Some("720")));
        assert!(result.is_err());
        Ok(())
    }

    #[test]
    fn ゼロ埋めされていない日付を正規化する() -> anyhow::Result<()> {
        let mut args = search_args(None, None);
        args.submitted_date = Some("2026-1-5".to_owned());
        let (condition, _) = build_search_condition(args)?;
        assert_eq!(condition.submitted_date.as_deref(), Some("2026-01-05"));

        let mut args = search_args(None, None);
        args.submitted_from = Some("2026-1-5".to_owned());
        args.submitted_to = Some("2026-12-31".to_owned());
        let (condition, _) = build_search_condition(args)?;
        assert_eq!(condition.submitted_from.as_deref(), Some("2026-01-05"));
        assert_eq!(condition.submitted_to.as_deref(), Some("2026-12-31"));
        Ok(())
    }
}
