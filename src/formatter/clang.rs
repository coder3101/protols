use std::borrow::Cow;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_lsp::lsp_types::{Position, Range, TextEdit};
use hard_xml::XmlRead;
use serde::Serialize;
use tokio::process::Command;

const CLANG_FORMAT_TIMEOUT: Duration = Duration::from_secs(5);

pub struct ClangFormatter {
    pub path: OsString,
    working_dir: Option<PathBuf>,
}

#[derive(XmlRead, Serialize, PartialEq, Debug)]
#[xml(tag = "replacements")]
struct Replacements<'a> {
    #[xml(child = "replacement")]
    replacements: Vec<Replacement<'a>>,
}

#[derive(XmlRead, Serialize, PartialEq, Debug)]
#[xml(tag = "replacement")]
struct Replacement<'a> {
    #[xml(attr = "offset")]
    offset: usize,
    #[xml(attr = "length")]
    length: usize,
    #[xml(text)]
    text: Cow<'a, str>,
}

impl Replacement<'_> {
    fn offset_to_position(offset: usize, content: &str) -> Option<Position> {
        if offset > content.len() {
            return None;
        }

        // Use floor_char_boundary to ensure we don't slice in the middle of a
        // multi-byte UTF-8 character (e.g., Cyrillic), which would cause a panic.
        // This handles slight offset shifts caused by different OS line endings.
        let safe_offset = content.floor_char_boundary(offset);

        let up_to_offset = &content[..safe_offset];
        let line = up_to_offset.matches('\n').count();
        let last_newline = up_to_offset.rfind('\n').map_or(0, |pos| pos + 1);

        // LSP uses UTF-16 code units for character positions
        // Count UTF-16 code units from last newline to offset
        let text_after_newline = &up_to_offset[last_newline..];
        let character = text_after_newline.encode_utf16().count();

        Some(Position {
            line: u32::try_from(line).ok()?,
            character: u32::try_from(character).ok()?,
        })
    }

    fn try_into_text_edit(self, content: &str) -> Option<TextEdit> {
        Some(TextEdit {
            range: Range {
                start: Self::offset_to_position(self.offset, content)?,
                end: Self::offset_to_position(self.offset.checked_add(self.length)?, content)?,
            },
            new_text: self.text.into_owned(),
        })
    }
}

impl ClangFormatter {
    pub fn new(cmd: OsString, working_dir: Option<PathBuf>) -> Self {
        Self {
            path: cmd,
            working_dir,
        }
    }

    /// # Cancellation safety
    ///
    /// This method is cancel safe.
    pub async fn format_document(&self, filename: &str, content: &str) -> Option<Vec<TextEdit>> {
        let output = self.run_clang_format(filename, content, &[]).await?;
        Self::output_to_textedit(&output, content)
    }

    pub async fn format_document_range(
        &self,
        r: &Range,
        filename: &str,
        content: &str,
    ) -> Option<Vec<TextEdit>> {
        let line_arg = range_to_lines_arg(r);
        let extra_args = ["--lines", &line_arg];

        let output = self
            .run_clang_format(filename, content, &extra_args)
            .await?;
        Self::output_to_textedit(&output, content)
    }

    async fn run_clang_format(
        &self,
        filename: &str,
        content: &str,
        extra_args: &[&str],
    ) -> Option<String> {
        let mut c = Command::new(&self.path);

        if let Some(wd) = &self.working_dir {
            c.current_dir(wd);
        }

        c.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .args(["--output-replacements-xml", "--assume-filename", filename])
            .args(extra_args)
            .kill_on_drop(true);

        let process = async {
            use tokio::io::AsyncWriteExt as _;

            let mut child = c.spawn()?;

            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(content.as_bytes()).await?;
            }

            child.wait_with_output().await
        };

        let output_result = tokio::time::timeout(CLANG_FORMAT_TIMEOUT, process)
            .await
            .inspect_err(|_| {
                tracing::error!(
                    filename,
                    timeout_ms = CLANG_FORMAT_TIMEOUT.as_millis(),
                    "clang-format execution timed out and was killed"
                );
            })
            .ok()?;

        let output = output_result
            .inspect_err(|error| tracing::error!(%error, "failed to run clang-format"))
            .ok()?;

        if output.status.success() {
            Some(
                String::from_utf8(output.stdout)
                    .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned()),
            )
        } else {
            tracing::error!(
                status = output.status.code(),
                error = %String::from_utf8_lossy(&output.stderr),
                "failed to execute clang-format"
            );
            None
        }
    }

    fn output_to_textedit(output: &str, content: &str) -> Option<Vec<TextEdit>> {
        let r = Replacements::from_str(output)
            .inspect_err(|error| tracing::warn!(?error, "failed to parse clang-format XML"))
            .ok()?;

        r.replacements
            .into_iter()
            .map(|r| r.try_into_text_edit(content))
            .collect()
    }
}

fn range_to_lines_arg(range: &Range) -> String {
    let start = range.start.line.saturating_add(1);
    let end_line = if range.end.character == 0 && range.end.line > range.start.line {
        range.end.line - 1
    } else {
        range.end.line
    };
    let end = end_line.saturating_add(1);
    format!("{start}:{end}")
}

#[cfg(test)]
mod test {
    use insta::{assert_yaml_snapshot, with_settings};

    use super::*;

    #[test]
    fn reading_xml() {
        let c = include_str!("input/replacement.xml");
        let r = Replacements::from_str(c).unwrap();
        assert_yaml_snapshot!(r);
    }

    #[test]
    fn reading_empty_xml() {
        let c = include_str!("input/empty.xml");
        let r = Replacements::from_str(c).unwrap();
        assert_yaml_snapshot!(r);
    }

    #[test]
    fn offset_to_position() {
        let c = include_str!("input/test.proto");
        let pos = vec![0, 4, 22, 999];
        for i in pos {
            with_settings!({description => c, info => &i}, {
                assert_yaml_snapshot!(Replacement::offset_to_position(i, c));
            });
        }
    }

    #[test]
    fn offset_to_position_cyrillic() {
        // Test with Cyrillic characters (multi-byte UTF-8)
        let c = include_str!("input/test_cyrillic.proto");
        // Byte offset 134 corresponds to UTF-16 code unit 77 from the start of line 1
        // (the comment line contains multi-byte UTF-8 characters)
        let pos = vec![0, 15, 134];
        for i in pos {
            with_settings!({description => c, info => &i}, {
                assert_yaml_snapshot!(Replacement::offset_to_position(i, c));
            });
        }
    }

    #[test]
    fn textedit_from_clang_output_cyrillic() {
        // Test that the complete flow works with Cyrillic characters
        // This simulates what clang-format would output for the Cyrillic comment
        let content = include_str!("input/test_cyrillic.proto");

        // We use a dynamic offset instead of a hardcoded byte index (like 134)
        // because Windows uses CRLF (\r\n) while Linux uses LF (\n).
        // Git's autocrlf can shift byte positions on Windows, potentially
        // landing a fixed offset in the middle of a multi-byte UTF-8 character
        // (like Cyrillic). Finding the target string in memory ensures we hit
        // the correct character boundary regardless of the OS line endings.
        let target = " removed_not_true";
        let offset = content
            .find(target)
            .expect("Could not find target in content");
        let xml_output = format!(
            r"<?xml version='1.0'?>
<replacements xml:space='preserve' incomplete_format='false'>
<replacement offset='{offset}' length='1'>
  // </replacement>
</replacements>"
        );

        let mut r = Replacements::from_str(&xml_output).unwrap();
        assert_eq!(r.replacements.len(), 1);

        let replacement = r.replacements.remove(0);
        assert_eq!(replacement.offset, offset);
        assert_eq!(replacement.length, 1);

        let text_edit = replacement.try_into_text_edit(content).unwrap();
        // The edit should be at line 1, character 77 (not 119)
        assert_eq!(text_edit.range.start.line, 1);
        assert_eq!(text_edit.range.start.character, 77);
        assert_eq!(text_edit.range.end.line, 1);
        assert_eq!(text_edit.range.end.character, 78);
    }

    #[test]
    fn range_to_lines_arg_handles_exclusive_end() {
        let range = |start_line, start_char, end_line, end_char| Range {
            start: Position::new(start_line, start_char),
            end: Position::new(end_line, end_char),
        };

        // Shift+Down / triple-click on line 3 (1-based line 4) ends at 4:0
        assert_eq!(range_to_lines_arg(&range(3, 0, 4, 0)), "4:4");
        // Selection inside one line
        assert_eq!(range_to_lines_arg(&range(3, 2, 3, 10)), "4:4");
        // Selection reaching into the next line
        assert_eq!(range_to_lines_arg(&range(3, 0, 4, 5)), "4:5");
        // Empty selection at line start must not underflow
        assert_eq!(range_to_lines_arg(&range(0, 0, 0, 0)), "1:1");
        // Inverted range shouldn't panic or underflow either
        assert_eq!(range_to_lines_arg(&range(4, 0, 3, 0)), "5:4");
    }
}
