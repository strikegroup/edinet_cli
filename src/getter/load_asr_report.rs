// SPDX-FileCopyrightText: 2026 Strike Group Co., Ltd.
//
// SPDX-License-Identifier: Apache-2.0

use anyhow::Context;

use super::asr_report::AsrReport;
use crate::store::asr_document_metadata::AsrDocumentMetadata;

/// `AsrDocumentMetadata` の doc_id を使って有価証券報告書を読み込む。
pub async fn load_asr_report_by_metadata(
    metadata: &AsrDocumentMetadata,
    api_key: Option<&str>,
    offline: bool,
) -> anyhow::Result<AsrReport> {
    let doc_id = metadata.doc_id.clone();
    load_asr_report_by_doc_id(&doc_id, api_key, offline).await
}

/// `doc_id` のみを使って有価証券報告書を読み込む。
#[tracing::instrument(level = "trace", name = "report.load", skip(api_key))]
pub async fn load_asr_report_by_doc_id(
    doc_id: &str,
    api_key: Option<&str>,
    offline: bool,
) -> anyhow::Result<AsrReport> {
    crate::document_id::validate(doc_id)?;
    let cache_root = cache_root_dir()?;
    let csv_path = if offline {
        find_cached_asr_csv(doc_id, &cache_root)?
    } else {
        let api_key = api_key.ok_or_else(|| anyhow::anyhow!("EDINET API key is required"))?;
        find_or_download_asr_csv(doc_id, &cache_root, api_key).await?
    };
    let mut reader = super::load_local_csv::load_csv_from_path(&csv_path)?;

    super::extract_asr_report::extract_asr_report_from_csv(&mut reader)
}

fn cache_root_dir() -> anyhow::Result<std::path::PathBuf> {
    if let Ok(path) = std::env::var("ASRS_CSV_CACHE_DIR") {
        return Ok(std::path::PathBuf::from(path));
    }

    crate::app_paths::default_csv_cache_dir()
}

fn find_cached_asr_csv(
    doc_id: &str,
    cache_root: &std::path::Path,
) -> anyhow::Result<std::path::PathBuf> {
    let extract_dir = cache_root.join(doc_id);
    find_asr_csv_path(&extract_dir)
        .map_err(|_| anyhow::anyhow!("ASR CSV cache miss for {} at {:?}", doc_id, extract_dir))
}

async fn find_or_download_asr_csv(
    doc_id: &str,
    cache_root: &std::path::Path,
    api_key: &str,
) -> anyhow::Result<std::path::PathBuf> {
    let extract_dir = cache_root.join(doc_id);
    if let Ok(path) = find_asr_csv_path(&extract_dir) {
        return Ok(path);
    }

    // ZIP と展開先を取得ごとに分離する。共有パスには完成したディレクトリだけを公開する。
    std::fs::create_dir_all(cache_root).context("failed to create CSV cache directory")?;
    let staging = tempfile::Builder::new()
        .prefix(&format!(".{doc_id}-"))
        .tempdir_in(cache_root)
        .context("failed to create CSV cache staging directory")?;
    let staged_extract = staging.path().join("extracted");
    super::download_document::download_and_extract_xbrl_csv_archive(
        doc_id,
        api_key,
        staging.path(),
        &staged_extract,
    )
    .await?;
    publish_asr_cache(&staged_extract, &extract_dir)
}

fn publish_asr_cache(
    staged_extract: &std::path::Path,
    extract_dir: &std::path::Path,
) -> anyhow::Result<std::path::PathBuf> {
    find_asr_csv_path(staged_extract)?;

    // 同一ファイルシステム内の rename により、読込み側に展開途中を見せない。
    // 先に別プロセスが公開していた場合は、その完成済みキャッシュを使う。
    match std::fs::rename(staged_extract, extract_dir) {
        Ok(()) => find_asr_csv_path(extract_dir),
        Err(error) => find_asr_csv_path(extract_dir).with_context(|| {
            format!(
                "failed to publish CSV cache at {}: {error}; retry after resolving the cache conflict",
                extract_dir.display()
            )
        }),
    }
}

fn find_asr_csv_path(extract_dir: &std::path::Path) -> anyhow::Result<std::path::PathBuf> {
    let csv_dir = extract_dir.join("XBRL_TO_CSV");
    let entries = std::fs::read_dir(&csv_dir)
        .with_context(|| format!("failed to read XBRL_TO_CSV directory at {:?}", csv_dir))?;

    for entry in entries {
        let entry = entry.context("failed to read CSV directory entry")?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }

        let Some(file_name) = path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };

        if file_name.ends_with(".csv") && file_name.to_ascii_lowercase().contains("asr") {
            return Ok(path);
        }
    }

    Err(anyhow::anyhow!("ASR CSV file not found"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const CSV_NAME: &str = "XBRL_TO_CSV/jpcrp030000-asr-test.csv";

    fn csv_content() -> Vec<u8> {
        let tsv = "要素ID\t項目名\tコンテキストID\t相対年度\t連結・個別\t期間・時点\tユニットID\t単位\t値\n\
            jpcrp_cor:CompanyHistoryTextBlock\t沿革\tFilingDateInstant\t\t\t時点\t\t\t沿革本文\n";
        tsv.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn write_archive(path: &std::path::Path) -> anyhow::Result<()> {
        let mut writer = zip::ZipWriter::new(std::fs::File::create(path)?);
        writer.start_file(CSV_NAME, zip::write::SimpleFileOptions::default())?;
        writer.write_all(&csv_content())?;
        writer.finish()?;
        Ok(())
    }

    fn read_report(path: &std::path::Path) -> anyhow::Result<serde_json::Value> {
        let mut reader = super::super::load_local_csv::load_csv_from_path(path)?;
        let report = super::super::extract_asr_report::extract_asr_report_from_csv(&mut reader)?;
        assert_eq!(
            report.company_overview.company_history.as_deref(),
            Some("沿革本文")
        );
        Ok(serde_json::to_value(report)?)
    }

    #[test]
    fn 展開途中のcsvは見えず公開後は完成したreportを読める() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let staging = tempfile::tempdir_in(root.path())?;
        let extracted = staging.path().join("extracted");
        let csv_path = extracted.join(CSV_NAME);
        std::fs::create_dir_all(csv_path.parent().unwrap())?;
        let content = csv_content();
        let mut file = std::fs::File::create(&csv_path)?;
        file.write_all(&content[..content.len() / 2])?;

        assert!(find_cached_asr_csv("S100TEST", root.path()).is_err());
        assert!(!root.path().join("S100TEST").exists());

        file.write_all(&content[content.len() / 2..])?;
        drop(file);
        let published = publish_asr_cache(&extracted, &root.path().join("S100TEST"))?;

        assert_eq!(std::fs::read(&published)?, content);
        read_report(&find_cached_asr_csv("S100TEST", root.path())?)?;
        Ok(())
    }

    #[test]
    fn 同時公開した両方の取得処理が同じ完成済みreportを返す() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let barrier = std::sync::Barrier::new(2);
        let reports = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..2)
                .map(|_| {
                    scope.spawn(|| -> anyhow::Result<serde_json::Value> {
                        let staging = tempfile::tempdir_in(root.path())?;
                        let extracted = staging.path().join("extracted");
                        let csv_path = extracted.join(CSV_NAME);
                        std::fs::create_dir_all(csv_path.parent().unwrap())?;
                        std::fs::write(csv_path, csv_content())?;
                        barrier.wait();

                        let path = publish_asr_cache(&extracted, &root.path().join("S100TEST"))?;
                        read_report(&path)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<anyhow::Result<Vec<_>>>()
        })?;

        assert_eq!(reports[0], reports[1]);
        Ok(())
    }

    #[tokio::test]
    async fn 展開失敗や中断で残った一時領域を無視して再取得できる() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let abandoned = tempfile::tempdir_in(root.path())?;
        let archive = abandoned.path().join("S100TEST.zip");
        // 1 件目の CSV を展開した後に危険なエントリで失敗させる。
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&archive)?);
        writer.start_file(CSV_NAME, zip::write::SimpleFileOptions::default())?;
        writer.write_all(&csv_content()[..20])?;
        writer.start_file("../unsafe", zip::write::SimpleFileOptions::default())?;
        writer.write_all(b"unsafe")?;
        writer.finish()?;
        let extracted = abandoned.path().join("extracted");

        assert!(
            crate::zip_archive::extract(&archive, &extracted)
                .await
                .is_err()
        );
        assert!(extracted.join(CSV_NAME).exists());
        assert!(find_cached_asr_csv("S100TEST", root.path()).is_err());

        let retry = tempfile::tempdir_in(root.path())?;
        let archive = retry.path().join("S100TEST.zip");
        write_archive(&archive)?;
        let extracted = retry.path().join("extracted");
        crate::zip_archive::extract(&archive, &extracted).await?;
        let path = publish_asr_cache(&extracted, &root.path().join("S100TEST"))?;
        read_report(&path)?;
        Ok(())
    }

    #[test]
    fn 先に公開されたキャッシュを後発の取得処理が書き換えない() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let existing = root.path().join("S100TEST");
        std::fs::create_dir_all(existing.join("XBRL_TO_CSV"))?;
        std::fs::write(existing.join(CSV_NAME), csv_content())?;
        let staging = tempfile::tempdir_in(root.path())?;
        std::fs::create_dir_all(staging.path().join("XBRL_TO_CSV"))?;
        std::fs::write(staging.path().join(CSV_NAME), b"different content")?;

        let path = publish_asr_cache(staging.path(), &existing)?;

        assert_eq!(std::fs::read(path)?, csv_content());
        Ok(())
    }

    #[test]
    fn 有報csvがない展開結果は公開しない() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let staging = tempfile::tempdir_in(root.path())?;
        let target = root.path().join("S100TEST");

        assert!(publish_asr_cache(staging.path(), &target).is_err());
        assert!(!target.exists());
        Ok(())
    }

    #[test]
    fn オフライン取得はキャッシュがなければ理由を示して失敗する() -> anyhow::Result<()> {
        let temp_dir = std::env::temp_dir().join(format!(
            "asrs_getter_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));

        let result = find_cached_asr_csv("S100MISSING", &temp_dir);

        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("ASR CSV cache miss for S100MISSING")
        );
        assert!(!temp_dir.exists());
        Ok(())
    }

    #[test]
    fn オフライン取得は書類idに対応する有価証券報告書csvを使う() -> anyhow::Result<()> {
        let temp_dir = std::env::temp_dir().join(format!(
            "asrs_getter_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        let csv_dir = temp_dir.join("S100CACHED").join("XBRL_TO_CSV");
        std::fs::create_dir_all(&csv_dir)?;
        let target = csv_dir.join("jpcrp030000-asr-001_E00000-000_2026-03-31_01_2026-04-01.csv");
        std::fs::write(&target, [])?;

        let found = find_cached_asr_csv("S100CACHED", &temp_dir)?;

        assert_eq!(found, target);
        std::fs::remove_dir_all(temp_dir)?;
        Ok(())
    }
}
