"""Exercise the merge predicate and verify the release and CI dependency graphs."""

import json
from pathlib import Path
import subprocess
import unittest

import yaml


def jobs(name):
    return yaml.safe_load(Path(f".github/workflows/{name}.yml").read_text())["jobs"]


class WorkflowTests(unittest.TestCase):
    def test_aggregate_rejects_missing_replaced_and_unsuccessful_jobs(self):
        ci = jobs("ci")
        gate = ci.pop("gate")
        self.assertEqual(gate["name"], "HTLK Quality Gate")
        self.assertEqual(gate["if"], "always()")
        self.assertCountEqual(gate["needs"], ci)
        script = gate["steps"][-1]["run"]
        predicate = script.split("jq -e '", 1)[1].split("'", 1)[0]

        def evaluate(results):
            return subprocess.run(
                ["jq", "-e", predicate], input=json.dumps(results), text=True, capture_output=True
            ).returncode

        success = {name: {"result": "success"} for name in ci}
        self.assertEqual(evaluate(success), 0)
        for name in ci:
            missing = success.copy()
            del missing[name]
            self.assertEqual(evaluate(missing), 1)
            self.assertEqual(evaluate({**missing, "other": {"result": "success"}}), 1)
            for result in ("skipped", "cancelled", "failure"):
                self.assertEqual(evaluate({**success, name: {"result": result}}), 1)

    def test_validation_is_required_for_publication_and_merge(self):
        release = jobs("release")
        publish = release.pop("publish")
        self.assertCountEqual(publish["needs"], release)
        for pipeline in [jobs("ci"), release]:
            for job, workflow in [("library", "gates"), ("coverage", "coverage"), ("postgres", "postgres")]:
                self.assertEqual(pipeline[job]["uses"], f"./.github/workflows/{workflow}.yml")
                self.assertNotIn("if", pipeline[job])
        library = jobs("gates")
        self.assertTrue({"security", "compatibility", "portable", "mutation", "structure"} <= library.keys())
        structure = library["structure"]
        self.assertNotIn("if", structure)
        self.assertIn('bash tools/quality.sh policy "$BASE"', structure["steps"][-1]["run"])
        self.assertEqual(set(jobs("postgres")["postgres"]["strategy"]["matrix"]["version"]), {"16", "18"})
        modes = jobs("coverage")["coverage"]["strategy"]["matrix"]["include"]
        self.assertEqual({item["mode"] for item in modes}, {"line", "branch"})

    def test_timeouts_and_immutable_external_actions(self):
        for path in Path(".github/workflows").glob("*.yml"):
            for name, job in jobs(path.stem).items():
                if "runs-on" in job:
                    self.assertGreater(job.get("timeout-minutes", 0), 0, name)
                for item in [job, *job.get("steps", [])]:
                    self.assertFalse(item.get("continue-on-error"), name)
                    action = item.get("uses", "")
                    if action and not action.startswith("./"):
                        self.assertRegex(action, r"@[a-f0-9]{40}$")
