"""Offline release.yml contract tests: python -I apps/desktop/scripts/test-release-workflow.py

Requires PyYAML and pwsh. Run only trusted local workflow code. The child receives
synthetic inputs, no inherited credentials, and no external commands on PATH.
"""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

import yaml


ROOT = Path(__file__).resolve().parents[3]
WORKFLOW = yaml.load((ROOT / ".github/workflows/release.yml").read_text(encoding="utf-8"),
                     Loader=yaml.BaseLoader)  # keep "on" and action inputs as strings
JOBS = WORKFLOW["jobs"]
SHA = "1234567890abcdef" * 2 + "12345678"


def step(job, **matcher):
    found, = [s for s in JOBS[job]["steps"] if matcher.items() <= s.items()]
    return found


class ReleaseWorkflow(unittest.TestCase):
    def run_step(self, script, *, failure=None, **env):
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp, "output")
            result = subprocess.run(
                [shutil.which("pwsh"), "-NoProfile", "-NonInteractive", "-Command", script],
                cwd=tmp, capture_output=True, text=True, encoding="utf-8", timeout=30,
                env={**{k: os.environ[k] for k in ("SystemRoot", "TEMP", "TMP") if k in os.environ},
                     "PATH": tmp, "RUNNER_TEMP": tmp, "GITHUB_OUTPUT": str(output), **env},
            )
            if failure:
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(failure, result.stderr)
            else:
                self.assertEqual(result.returncode, 0, result.stderr)
            if output.exists():
                return dict(line.split("=", 1) for line in output.read_text(encoding="utf-8").splitlines())
            return result.stdout

    def meta(self, ref, event="push", sha=SHA, **env):
        return self.run_step(step("build", id="meta")["run"], EVENT_NAME=event,
                             EVENT_REF=ref, EVENT_REF_NAME=ref.split("/", 2)[2], EVENT_SHA=sha, **env)

    def test_triggers_and_permissions(self):
        self.assertEqual(set(WORKFLOW["on"]), {"push", "workflow_dispatch"})
        self.assertEqual(WORKFLOW["on"]["push"], {"branches": ["dev"], "tags": ["v*"]})
        self.assertEqual(set(JOBS), {"build", "publish"})
        self.assertEqual(WORKFLOW["permissions"], {"contents": "read"})
        self.assertNotIn("permissions", JOBS["build"])
        self.assertEqual(JOBS["build"]["if"], "github.event.deleted != true")
        self.assertEqual(JOBS["publish"]["permissions"], {"contents": "write"})
        self.assertEqual(JOBS["publish"]["needs"], "build")
        self.assertEqual(" ".join(JOBS["publish"]["if"].split()),
                         "needs.build.outputs.release_tag != '' && (github.event_name == 'workflow_dispatch' || "
                         "(github.event_name == 'push' && startsWith(github.ref, 'refs/tags/v')))")
        self.assertNotRegex(str(JOBS["build"]), r"github\.token|secrets\.|GH_TOKEN|gh release|git (push|tag)")
        self.assertEqual(JOBS["build"]["outputs"]["release_tag"], "${{ steps.meta.outputs.release_tag }}")
        self.assertEqual(JOBS["build"]["outputs"]["full_sha"], "${{ steps.git.outputs.full_sha }}")

    def test_single_build_and_artifact(self):
        checkout = step("build", uses="actions/checkout@v4")["with"]
        self.assertEqual(checkout["persist-credentials"], "false")
        self.assertEqual(checkout["ref"], "${{ steps.meta.outputs.checkout_ref }}")
        self.assertEqual(step("build", id="meta")["env"]["EVENT_SHA"], "${{ github.sha }}")
        self.assertEqual(step("build", run="pwsh -File apps/desktop/scripts/windows-ci.ps1")["if"],
                         "steps.meta.outputs.run_tests == 'true'")
        self.assertEqual(str(JOBS).count("pwsh -File apps/desktop/scripts/package-windows-release.ps1"), 1)
        self.assertNotIn("-SkipNsis", str(JOBS))
        upload = step("build", uses="actions/upload-artifact@v4")["with"]
        download = step("publish", uses="actions/download-artifact@v4")["with"]
        self.assertEqual(upload["if-no-files-found"], "error")
        version = "${{ steps.meta.outputs.version }}"
        tag = "${{ needs.build.outputs.release_tag }}"
        self.assertEqual(upload["name"], f"HAJIMI-Drop-{version}-windows-x64")
        self.assertEqual(upload["path"], f"dist/release-{version}/*")
        self.assertEqual(download["name"], upload["name"].replace(version, tag))
        self.assertEqual(download["path"], "${{ runner.temp }}/release-" + tag)

    def test_package_names_and_checksums(self):
        package = step("build", name="Build and package Windows Release artifacts")
        self.assertEqual(package["env"]["VERSION"], "${{ steps.meta.outputs.version }}")
        # Stand in for the nested packager, then run the workflow's rename and checksum checks.
        script = """
        function pwsh {
            param($File, $Version, $OutDir)
            $global:LASTEXITCODE = 0
            $null = New-Item -ItemType Directory -Path $OutDir -Force
            Set-Content "$OutDir/setup.exe" installer
            if (!$env:OMIT_ZIP) {
                Set-Content "$OutDir/HAJIMI-Drop-$Version-windows-x64-portable.zip" portable
            }
        }
        """ + package["run"]
        version = f"dev-{SHA}"
        output = self.run_step(script, VERSION=version)
        for suffix in ("setup.exe", "portable.zip"):
            self.assertIn(f"  HAJIMI-Drop-{version}-windows-x64-{suffix}", output)
        self.run_step(script, VERSION=version, OMIT_ZIP="1", failure="Expected portable ZIP")

    def test_dev_forces_exact_commit_and_ci_without_tag(self):
        meta = self.meta("refs/heads/dev", INPUT_RUN_TESTS="false", INPUT_TAG="beta", INPUT_REF="main")
        self.assertEqual(meta, dict(version=f"dev-{SHA}", release_tag="", target_ref=SHA,
                                   checkout_ref=SHA, is_short_sha="false", is_prerelease="false",
                                   is_draft="false", run_tests="true"))
        self.meta("refs/heads/dev", sha="dev", failure="Invalid dev commit")
        self.meta("refs/heads/main", failure="Unsupported")
        self.meta("refs/tags/beta", failure="Unsupported")
        self.meta("refs/heads/dev", event="pull_request", failure="Unsupported")

    def test_dev_rejects_checkout_drift(self):
        self.run_step("function git { '0000000' }\n" + step("build", id="git")["run"],
                      GITHUB_EVENT_NAME="push", GITHUB_REF="refs/heads/dev", GITHUB_SHA=SHA,
                      IS_SHORT_SHA="false", failure="Unexpected dev commit")

    def test_release_inputs(self):
        tag = self.meta("refs/tags/v1.2-rc.1", INPUT_RUN_TESTS="false")
        self.assertEqual(tag["version"], tag["release_tag"])
        self.assertEqual(tag["release_tag"], "v1.2-rc.1")
        self.assertEqual((tag["is_prerelease"], tag["run_tests"], tag["checkout_ref"]), ("true", "true", ""))
        stable = self.meta("refs/tags/v1.2")
        self.assertEqual((stable["is_prerelease"], stable["target_ref"]), ("false", "refs/tags/v1.2"))
        for ref in ("", "feature/test", SHA, SHA[:7]):
            manual = self.meta("refs/heads/dev", "workflow_dispatch", INPUT_REF=ref, INPUT_TAG="beta",
                               INPUT_RUN_TESTS="false", INPUT_DRAFT="true", INPUT_PRERELEASE="false")
            self.assertEqual(manual, dict(version="beta", release_tag="beta", target_ref=ref or "dev",
                                         checkout_ref="" if ref == SHA[:7] else ref,
                                         is_short_sha=str(ref == SHA[:7]).lower(), is_prerelease="false",
                                         is_draft="true", run_tests="false"))
        self.meta("refs/heads/dev", "workflow_dispatch", INPUT_TAG="../beta", failure="Invalid release_tag")
        self.meta("refs/heads/dev", "workflow_dispatch", INPUT_TAG="beta", INPUT_REF="-bad",
                  failure="Invalid target ref")

    def test_publish_contract(self):
        # Execute the real publication logic with only temporary fixtures and CLI doubles.
        script = """
        $null = New-Item -ItemType Directory -Path release-v1
        Set-Content release-v1/SHA256SUMS.txt fixture
        function git { Write-Output "git $args" }
        function gh {
            $global:LASTEXITCODE = 0
            if ($args[1] -eq 'view') {
                if (!$env:EXISTING_PRE) { $global:LASTEXITCODE = 1; return }
                return $env:EXISTING_PRE
            }
            Write-Output "gh $args"
        }
        """ + step("publish", name="Publish GitHub Release")["run"]
        created = self.run_step(script, RELEASE_TAG="v1", FULL_SHA=SHA, TARGET_REF="dev",
                                IS_DRAFT="true", IS_PRERELEASE="true")
        self.assertIn(f"gh release create v1 --target {SHA}", created)
        self.assertIn("--prerelease --draft", created)
        self.assertNotIn("git push", created)
        for existing, requested in (("false", "false"), ("false", "true"), ("true", "false"), ("true", "true")):
            allow = existing == requested == "true"
            output = self.run_step(script, RELEASE_TAG="v1", FULL_SHA=SHA, TARGET_REF="dev",
                                   EXISTING_PRE=existing, IS_PRERELEASE=requested,
                                   failure=None if allow else "refusing to force-move")
            self.assertEqual("git push" in output, allow)
            self.assertEqual("gh release upload" in output, allow)
            self.assertEqual("gh release edit" in output, allow)


if __name__ == "__main__":
    unittest.main(verbosity=2)
