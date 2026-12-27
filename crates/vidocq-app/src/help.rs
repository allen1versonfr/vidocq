//! The text of `Vidocq.exe --help`. Every mode `main` knows has one line here.

pub const TEXT: &str = r"Vidocq

Usage: Vidocq.exe [mode] [arguments]
With no mode, or an unknown one, the window opens.

<profile> is the handle of a saved person. What is saved is under %LOCALAPPDATA%\Vidocq.

Faces
  In Person graph, pick a person and open Faces. Choose a folder of saved
  pictures and click Scan pictures. Vidocq compares faces with the person's
  profile pictures on this computer. The first scan downloads the models
  and runtime. Click a match to open the file.

Modes
  --help                  Print this page. No arguments.
  --reports <folder>      Open the window with this reports folder.
  --watch-stories <profile>  Check stories and highlights once, save what is new
                            and any location stickers (Mentions page, Places).
  --watch-churn <profile>    Check once for a changed handle, follow the new one.
  --watch-alts <profile>     Check what is saved once for new alt account leads.
  --digest <profile>         Make one summary of what is new, from what is saved.
  test-sites <output>     Test every site and write which ones work.

Checks and development
  --smoke-test <report> [dashboard-folder]  Check the bundled engine and app parts.
  validate-information-document <input> <output>  Check an information JSON file.
  compare-benchmarks <first> <second> <output>    Compare two benchmark results.

  Benchmarks on a dataset, checked against its checksum file:
  benchmark <dataset> <checksum> <output> [supplemental]           Sherlock.
  benchmark-variants <dataset> <checksum> <output> [supplemental]  Sherlock, similar spellings.
  benchmark-calibrated <dataset> <checksum> <output> <calibration>           Sherlock, calibrated.
  benchmark-calibrated-variants <dataset> <checksum> <output> <calibration>  Calibrated, similar spellings.
  benchmark-native <dataset> <checksum> <output> [supplemental]                    Vidocq search.
  benchmark-native-variants <dataset> <checksum> <output> [supplemental]           Similar spellings.
  benchmark-native-expanded-variants <dataset> <checksum> <output> [supplemental]  More spellings.
  benchmark-native-typo-variants <dataset> <checksum> <output> [supplemental]      Typing mistakes.
  benchmark-supplemental <dataset> <checksum> <output> [supplemental]                    Extra lookup.
  benchmark-supplemental-variants <dataset> <checksum> <output> [supplemental]           Similar spellings.
  benchmark-supplemental-expanded-variants <dataset> <checksum> <output> [supplemental]  More spellings.
  benchmark-supplemental-typo-variants <dataset> <checksum> <output> [supplemental]      Typing mistakes.

  Offline fixture reports, written to a new file:
  benchmark-directory-fixture <output>           Directory lookup.
  benchmark-account-evidence-fixture <output>    Account evidence.
  benchmark-phone-fixture <output>               Phone lookup.
  benchmark-address-fixture <output>             Address lookup.
  benchmark-association-fixture <output>         Associations.
  benchmark-native-evidence-fixture <output>     Vidocq search evidence.
  benchmark-supplied-platforms-fixture <output>  Supplied platforms.

Used by the updater, not by hand
  --apply-github-update <target> <candidate> <expected> [pid]  Put a downloaded update in place.

Exit codes
  0  It worked. A watcher that finds nothing, or something, also exits 0.
  1  It failed, or (--watch-stories) something was not checked or saved.
  2  Wrong arguments, or a <profile> that can't be a handle.
";

#[cfg(test)]
mod tests {
    #[test]
    fn every_mode_main_knows_has_a_line() {
        let source = include_str!("main.rs");
        let body = &source[source.find("fn main()").unwrap()..];
        let body = &body[..body.find("#[cfg(test)]").unwrap()];
        // The two ways `main` names a mode: `== "x"` and `Some("x")`.
        let modes: Vec<_> = ["== \"", "Some(\""]
            .iter()
            .flat_map(|start| body.split(start).skip(1))
            .filter_map(|rest| rest.split('"').next())
            .collect();
        assert!(modes.contains(&"--digest") && modes.contains(&"benchmark"));
        for mode in modes {
            assert!(
                super::TEXT
                    .lines()
                    .any(|line| line.split_whitespace().next() == Some(mode)),
                "no help line for {mode}"
            );
        }
    }
}
