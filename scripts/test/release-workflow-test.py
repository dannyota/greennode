import json
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


WORKFLOW = Path(__file__).resolve().parents[2] / ".github/workflows/release.yml"


def parse_workflow(text):
    module = WORKFLOW.parents[2] / "node_modules/js-yaml"
    result = subprocess.run(
        ["node", "-e", "const y=require(process.argv[1]);let s='';process.stdin.setEncoding('utf8');process.stdin.on('data',c=>s+=c);process.stdin.on('end',()=>process.stdout.write(JSON.stringify(y.load(s))));", str(module)],
        input=text, capture_output=True, text=True,
    )
    assert result.returncode == 0, "YAML parser failed"
    return json.loads(result.stdout)


def validate(text):
    assert '__CARGO_TEST' not in text, 'Cargo test override'
    assert not re.search(r'\$\{[A-Za-z_][A-Za-z0-9_]*//', text), 'pattern substitution'
    workflow = parse_workflow(text)
    assert '__CARGO_TEST' not in json.dumps(workflow), 'Cargo test override'
    assert workflow.get('on') == {'push': {'tags': ['v*']}}, "trigger"
    assert workflow.get('permissions') == {}, "default permissions"
    jobs = re.split(r"(?m)^  ([a-z][a-z-]*):\n", text.split("\njobs:\n", 1)[1])
    sections = dict(zip(jobs[1::2], jobs[2::2]))
    parsed_jobs = workflow['jobs']
    assert "release" in sections, "release job"
    assert next(iter(sections)) == "verify", "verify must be first"
    assert 'concurrency:\n  group: release\n  cancel-in-progress: false\n' in text, "release concurrency"
    verify = sections["verify"]
    for required in ('fetch-depth: 0', 'persist-credentials: false', 'git merge-base --is-ancestor "$EVENT_SHA" origin/master', 'refs/tags/$TAG^{commit}', 'test "$commit" = "$EVENT_SHA"'):
        assert required in verify, f"verify {required}"
    for name, job in parsed_jobs.items():
        permissions = job.get('permissions', workflow['permissions'])
        assert permissions == {'contents': 'write' if name == 'release' else 'read'}, f"{name} permissions"
        assert 'environment' not in job, f"{name} environment"
        for step in job.get('steps', []):
            if step.get('uses', '').startswith('actions/checkout@'):
                assert step.get('with', {}).get('ref') == '${{ github.sha }}', f"{name} checkout ref"
            command = step.get('run', '')
            assert isinstance(command, str), f"{name} run command"
            if re.search(r'\bcargo\b|\bmake\b|__command-inventory|scripts/|target/.*greennode|extracted.*greennode|(?:^|[\s;|])\./|\bgreennode(?:\.exe)?(?:\s|$)', command, re.I):
                env = {**workflow.get('env', {}), **job.get('env', {}), **step.get('env', {})}
                assert not any(re.search(r'token|secret|password|credential', str(k), re.I) or re.search(r'github\.token|secrets\.', str(v), re.I) for k, v in env.items()), f"{name} token on tagged code"
        assert name in sections, f"{name} section"
        section = sections[name]
        if name != "verify":
            needs = job.get('needs', [])
            assert 'verify' in ([needs] if isinstance(needs, str) else needs), f"{name} needs verify"
            checks = [step for step in job['steps'] if step.get('name') == 'Verify checkout']
            assert len(checks) == 1 and checks[0].get('env', {}).get('COMMIT') == '${{ github.sha }}', f"{name} checkout commit"
            assert checks[0].get('run') == 'test "$(git rev-parse HEAD)" = "$COMMIT"', f"{name} checkout validation"
        if name == 'release':
            for step in job['steps']:
                if 'run' in step:
                    shell = step.get('shell', job.get('defaults', {}).get('run', {}).get('shell', workflow.get('defaults', {}).get('run', {}).get('shell')))
                    assert shell == 'bash', "release shell"
            assert all(not re.search(r'(?<![\w/])(?:\./|scripts/)', step.get('run', '')) and not step.get('uses', '').startswith('./') for step in job['steps']), f"{name} repository script"
    assert sections['inventory'].index('name: Find preceding release') < sections['inventory'].index('name: Check shipped commands'), "inventory token before tagged code"
    assert 'generate-notes' in sections['release'] and 'First release.' in sections['release'] and '.commits[]' in sections['release'], "inline release notes"
    assert 'name: staged-crates' in sections['packages'] and 'name: staged-crates' in sections['receipt'], "staged crates artifact"
    assert 'packages' in parsed_jobs['receipt']['needs'] and 'verify-packages' in parsed_jobs['receipt']['needs'] and 'packages' in parsed_jobs['verify-packages']['needs'], "receipt needs packaging"
    assert any(step.get('with', {}).get('path') == '${{ runner.temp }}/staged-crates/*.crate' for step in parsed_jobs['packages']['steps']), "only staged archives uploaded"
    assert 'cargo ' not in sections['receipt'] and 'scripts/check-crate-release.py receipt' in sections['receipt'], "clean receipt job"
    assert 'scripts/check-crate-release.py receipt' not in sections['packages'], "untrusted packaging runner"
    assert 'scripts/release-notes.sh' not in sections['release'], "release executes tagged script"
    package = next(step['run'] for step in parsed_jobs['build']['steps'] if step.get('name') == 'Package')
    archive_commands = [line for line in package.splitlines() if '7z a ' in line or 'tar -C dist ' in line]
    assert len(archive_commands) == 2 and all('licenses/go-NOTICE' in line.rstrip(')').split() for line in archive_commands), "archive notice entry"
    assert 'cp crates/greennode-sdk/licenses/go-NOTICE dist/licenses/go-NOTICE' in package, "archive notice source"
    assert 'COPYFILE_DISABLE=1 tar -C dist' in package, "macOS archive metadata"
    verify_archive = next(step['run'] for step in parsed_jobs['release']['steps'] if step.get('name') == 'Verify archive contents')
    assert "'licenses/go-NOTICE': pathlib.Path('crates/greennode-sdk/licenses/go-NOTICE').read_bytes()" in verify_archive, "archive notice verification"
    assert 'verify-packages' in parsed_jobs['release']['needs'], "verified archives required"
    assert 'cargo +1.100.0 publish --workspace --dry-run --no-verify --locked --registry crates-io' in sections['packages'], "unbuilt staging"
    assert 'cargo +1.100.0 publish --workspace --dry-run --locked --registry crates-io' in sections['verify-packages'], "verified packaging"
    assert 'hashlib.sha256(path.read_bytes()).digest() == hashlib.sha256(other.read_bytes()).digest()' in sections['receipt'], "verified archive hashes"
    assert sections['receipt'].index('name: Compare staged archives') < sections['receipt'].index('scripts/check-crate-release.py receipt'), "compare before receipt"
    assert 'name: verified-crates' in sections['verify-packages'] and 'name: verified-crates' in sections['receipt'], "verified archive artifact"
    assert 'actions/download-artifact@' not in sections['verify-packages'], "verify job must not compare artifacts"
    assert any(step.get('with', {}).get('path') == '${{ runner.temp }}/verified-crates/*.crate' for step in parsed_jobs['verify-packages']['steps']), "only verified archives uploaded"
    verify_step = next(step for step in parsed_jobs['verify']['steps'] if step.get('name') == 'Verify release commit')
    assert verify_step.get('env', {}).get('EVENT_SHA') == '${{ github.sha }}', "verify event SHA"
    assert 'test "$(git rev-parse HEAD)" = "$EVENT_SHA"' in verify_step['run'], "verify checkout commit"
    publish_step = next(step for step in parsed_jobs['release']['steps'] if step.get('name') == 'Publish draft')
    assert publish_step.get('env', {}).get('COMMIT') == '${{ github.sha }}', "live tag event SHA"
    assert 'needs.inventory.outputs.previous' in sections['release'], "previous release identity"
    assert 'test "$previous" = "$EXPECTED_PREVIOUS"' in sections['release'], "previous release recheck"
    assert 'git/ref/tags/' in sections['release'] and 'test "$sha" = "$COMMIT"' in sections['release'], "live tag recheck"
    publish = sections['release'].split('      - name: Publish draft\n', 1)[1]
    assert publish.index('test "$previous" = "$EXPECTED_PREVIOUS"') < publish.index('git/ref/tags/') < publish.index('test "$sha" = "$COMMIT"') < publish.index('gh release edit'), "publish checks order"
    assert 'if [ -e .cargo/config ] || [ -L .cargo/config ] || [ -e .cargo/config.toml ] || [ -L .cargo/config.toml ]; then\n            exit 1\n          fi' in sections['packages'], "cargo config guard"
    assert '"target/$TARGET/release/greennode$EXT" __command-inventory > binary/inventory.json' in sections['build'], "matrix inventory export"
    assert re.search(r'(?m)^          path: binary/$', sections['build']), "matrix inventory artifact"
    for platform in ('darwin-arm64', 'linux-amd64', 'linux-arm64', 'windows-amd64'):
        assert f'platform: {platform}' in sections['build'], f"missing {platform} build"
        assert platform in sections['inventory'], f"missing {platform} inventory"
    assert 'cargo build' not in sections['inventory'], "no separate inventory build"
    assert 'cmp "$candidate" "$other"' in sections['inventory'], "identical inventories"
    assert 'shipped "$candidate" "$committed" "$RUNNER_TEMP/previous.json"' in sections['inventory'], "previous inventory gate"
    assert 'shipped "$candidate" "$committed" --first' in sections['inventory'], "first inventory gate"
    assert sections['inventory'].index('cmp "$candidate" "$other"') < sections['inventory'].index('shipped "$candidate"'), "verified candidate inventory"


class WorkflowTest(unittest.TestCase):
    def test_release_notes_offline(self):
        workflow = parse_workflow(WORKFLOW.read_text())
        step = next(s for s in workflow['jobs']['release']['steps'] if s.get('name') == 'Generate release notes')
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name in ('jq', 'grep', 'cat'):
                executable = shutil.which(name)
                self.assertIsNotNone(executable)
                (root / name).symlink_to(executable)
            gh = root / 'gh'
            gh.write_text('#!/bin/sh\ncase "$2" in */generate-notes) [ "${FAIL:-}" != body ] || exit 1; printf "%s\\n" "$BODY";; *) [ "${FAIL:-}" != compare ] || exit 1; case "$*" in *"per_page=100 --paginate --slurp"*) ;; *) exit 2;; esac; if [ -n "${COMPARISON_FILE:-}" ]; then cat "$COMPARISON_FILE"; else printf "%s\\n" "$COMPARISON"; fi;; esac\n')
            gh.chmod(0o755)
            url = 'https://github.com/dannyota/greennode/compare/v0.1.0...v0.2.0'
            comparison = {'commits': [{'parents': [{}], 'sha': '123456789', 'commit': {'message': 'Fix\nbody'}}, {'parents': [{}, {}], 'sha': 'abcdef123', 'commit': {'message': 'Merge'}}]}
            notes = f"## What's Changed\n* Fix (1234567)\n\n**Full Changelog**: {url}\n"
            for body, expected in [('First release notes', "## What's Changed\n\nFirst release.\n"), (url, notes), ('Changed\n' * 15000 + url, notes)]:
                env = {'PATH': directory, 'TAG': 'v0.2.0', 'REPOSITORY': 'dannyota/greennode', 'BODY': body, 'COMPARISON': json.dumps([comparison])}
                result = subprocess.run(['/bin/bash', '-e', '-o', 'pipefail', '-c', step['run']], cwd=root, env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual((root / 'notes.md').read_text(), expected)
            filler = {'parents': [{}, {}], 'sha': 'f' * 40, 'commit': {'message': 'x' * 2000}}
            first = dict(comparison, files=[{'patch': ' ' * 4000}] * 300, commits=comparison['commits'] + [filler] * 98)
            second = {'commits': [filler] * 99 + [{'parents': [{}], 'sha': '987654321', 'commit': {'message': 'Later\nbody'}}]}
            large_file = root / 'comparison.json'
            large_file.write_text(json.dumps([first, second]))
            env = {'PATH': directory, 'TAG': 'v0.2.0', 'REPOSITORY': 'dannyota/greennode', 'BODY': url, 'COMPARISON_FILE': str(large_file)}
            result = subprocess.run(['/bin/bash', '-e', '-o', 'pipefail', '-c', step['run']], cwd=root, env=env, capture_output=True, text=True, timeout=60)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((root / 'notes.md').read_text(), f"## What's Changed\n* Fix (1234567)\n* Later (9876543)\n\n**Full Changelog**: {url}\n")
            for body, response, fail in [('', '[{}]', ''), (' ', '[{}]', ''), (url, '', ''), (url, ' ', ''), (url, '[]', ''), (url, '{}', ''), (url, '[1]', ''), ('First release notes', '[{}]', 'body'), (url, '[{}]', 'compare')]:
                env = {'PATH': directory, 'TAG': 'v0.2.0', 'REPOSITORY': 'dannyota/greennode', 'BODY': body, 'COMPARISON': response, 'FAIL': fail}
                result = subprocess.run(['/bin/bash', '-e', '-o', 'pipefail', '-c', step['run']], cwd=root, env=env, capture_output=True, text=True)
                self.assertNotEqual(result.returncode, 0, (body, response, fail))

    def test_receipt_compares_archives(self):
        workflow = parse_workflow(WORKFLOW.read_text())
        step = next(s for s in workflow['jobs']['receipt']['steps'] if s.get('name') == 'Compare staged archives')
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for folder in ('staged-crates', 'verified-crates'):
                (root / folder).mkdir()
                for name in ('greennode', 'greennode-sdk'):
                    (root / folder / f'{name}-0.2.0.crate').write_bytes(name.encode())
            env = {'PATH': '/usr/bin:/bin', 'RUNNER_TEMP': directory, 'TAG': 'v0.2.0'}
            def run():
                return subprocess.run(['/bin/bash', '-e', '-o', 'pipefail', '-c', step['run']], env=env, capture_output=True, text=True).returncode
            self.assertEqual(run(), 0)
            archive = root / 'verified-crates/greennode-0.2.0.crate'
            archive.write_bytes(b'different')
            self.assertNotEqual(run(), 0)
            archive.unlink()
            self.assertNotEqual(run(), 0)
            archive.symlink_to(root / 'staged-crates/greennode-0.2.0.crate')
            self.assertNotEqual(run(), 0)
            archive.unlink()
            archive.write_bytes(b'greennode')
            (root / 'verified-crates/extra').write_bytes(b'extra')
            self.assertNotEqual(run(), 0)

    def test_predecessor_selector_consumes_long_input(self):
        workflow = parse_workflow(WORKFLOW.read_text())
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for records, expected in [('', ''), (''.join(f'{index:08d}\tv{index}.0.0\n' for index in range(100000)), 'v99999.0.0')]:
                (root / 'releases').write_text(records)
                for job, step_name in [('inventory', 'Find preceding release'), ('release', 'Publish draft')]:
                    with self.subTest(job=job, empty=not records):
                        step = next(s for s in workflow['jobs'][job]['steps'] if s.get('name') == step_name)
                        selector = next(line for line in step['run'].splitlines() if line.strip().startswith('previous='))
                        result = subprocess.run(['/bin/bash', '-e', '-o', 'pipefail', '-c', selector + '\nprintf "%s" "$previous"'], env={'PATH': '/usr/bin:/bin', 'RUNNER_TEMP': directory, 'LC_ALL': 'C'}, capture_output=True, text=True)
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertEqual(result.stdout, expected)

    def test_ci_installs_before_release_checks(self):
        ci = WORKFLOW.parent / 'ci.yml'
        steps = parse_workflow(ci.read_text())['jobs']['gates']['steps']
        install = next(i for i, step in enumerate(steps) if 'npm ci --ignore-scripts' in step.get('run', ''))
        checks = next(i for i, step in enumerate(steps) if step.get('run') == 'make release-checks')
        self.assertLess(install, checks)

    def test_checkout_needs_ref_rejected(self):
        text = WORKFLOW.read_text()
        needle = 'ref: ${{ github.sha }}'
        positions = [match.start() for match in re.finditer(re.escape(needle), text)]
        self.assertEqual(len(positions), 9)
        for index in positions:
            with self.subTest(index=index):
                broken = text[:index] + 'ref: ${{ needs.verify.outputs.commit }}' + text[index + len(needle):]
                with self.assertRaisesRegex(AssertionError, 'checkout ref'):
                    validate(broken)

    def test_pattern_substitution_rejected(self):
        text = WORKFLOW.read_text().replace('[[ $body =~ $nonblank ]] || exit 1', 'test -n "${body//[[:space:]]/}"')
        with self.assertRaisesRegex(AssertionError, 'pattern substitution'):
            validate(text)

    def test_job_token_rejected(self):
        text = WORKFLOW.read_text().replace('  packages:\n', '  packages:\n    env:\n      GH_TOKEN: ${{ github.token }}\n', 1)
        with self.assertRaisesRegex(AssertionError, 'token'):
            validate(text)

    def test_extra_write_job_rejected(self):
        text = WORKFLOW.read_text().replace('  packages:\n', '  extra:\n    permissions:\n      contents: write\n    steps: []\n  packages:\n', 1)
        with self.assertRaisesRegex(AssertionError, 'permissions'):
            validate(text)

    def test_release(self):
        validate(WORKFLOW.read_text())

    def test_cargo_test_variables_rejected(self):
        text = WORKFLOW.read_text()
        for variable in ('__CARGO_TEST_CRATES_IO_URL_DO_NOT_USE_THIS', '__CARGO_TEST_OTHER'):
            with self.subTest(variable=variable):
                with self.assertRaisesRegex(AssertionError, 'Cargo test override'):
                    validate(text.replace('  packages:\n', f'  packages:\n    env:\n      {variable}: fixture\n', 1))

    def test_commented_permission_and_trigger_regressions(self):
        text = WORKFLOW.read_text()
        cases = (
            ('    tags: ["v*"]\n\n', '    tags: ["v*"]\n\n  workflow_dispatch:\n\n'),
            ('      contents: read\n', '      contents: write # elevated\n'),
            ('      contents: write\n', '      contents: write\n      id-token: write # elevated\n'),
            ('      contents: read\n', '      contents: "write"\n'),
            ('permissions: {}\n', 'permissions:\n  contents: write\n'),
        )
        for old, new in cases:
            with self.subTest(old=old):
                self.assertIn(old, text)
                with self.assertRaises(AssertionError):
                    validate(text.replace(old, new, 1))

    def test_legitimate_inline_comments(self):
        text = WORKFLOW.read_text()
        text = text.replace('    tags: ["v*"]\n', '    tags: ["v*"] # release tags\n', 1)
        text = text.replace('      contents: read\n', '      contents: read # read only\n', 1)
        text = text.replace('      contents: write\n', '      contents: write # release only\n', 1)
        validate(text)

    def test_hostile_mutations(self):
        text = WORKFLOW.read_text()
        cases = (
            ('tags: ["v*"]', 'branches: [master]'),
            ('permissions: {}', 'permissions: read-all'),
            ('      contents: write', '      contents: read'),
            ('      contents: read', '      id-token: write'),
            ('    permissions:\n', '    environment: crates-io\n    permissions:\n'),
            ('  group: release\n', '  group: other\n'),
            ('git merge-base --is-ancestor', 'true #'),
            ('git merge-base --is-ancestor "$EVENT_SHA" origin/master', 'git merge-base --is-ancestor "$EVENT_SHA" origin/other'),
            ('test "$commit" = "$EVENT_SHA"', 'test "$commit" = "$TAG"'),
            ('refs/tags/$TAG^{commit}', 'refs/heads/master^{commit}'),
            ('    needs: verify\n', '    needs: checks\n'),
            ('ref: ${{ github.sha }}', 'ref: ${{ needs.verify.outputs.commit }}'),
            ('test "$(git rev-parse HEAD)" = "$COMMIT"', 'true'),
            ('      - name: Check shipped commands\n        env:\n', '      - name: Check shipped commands\n        env:\n          GH_TOKEN: ${{ github.token }}\n'),
            ('generate-notes', 'other-endpoint'),
            ('First release.', 'No notes.'),
            ('needs.inventory.outputs.previous', 'github.ref'),
            ('test "$previous" = "$EXPECTED_PREVIOUS"', 'true'),
            ('git/ref/tags/', 'git/refs/heads/'),
            ('test "$sha" = "$COMMIT"', 'true'),
            ('if [ -e .cargo/config ] || [ -L .cargo/config ] || [ -e .cargo/config.toml ] || [ -L .cargo/config.toml ]; then', 'if false; then'),
            ('__command-inventory > binary/inventory.json', '__command-inventory > /dev/null'),
            ('path: binary/', 'path: binary/greennode'),
            ('cmp "$candidate" "$other"', 'true'),
            ('shipped "$candidate"', 'shipped /dev/null'),
            ('needs: [verify, packages]', 'needs: [verify, checks]'),
            ('needs: [verify, packages, verify-packages]', 'needs: [verify, packages]'),
            ('path: ${{ runner.temp }}/verified-crates/*.crate', 'path: ${{ runner.temp }}/verified-crates/'),
            ('path: ${{ runner.temp }}/staged-crates/*.crate', 'path: ${{ runner.temp }}/staged-crates/'),
            ('--dry-run --no-verify --locked', '--dry-run --locked'),
            ('hashlib.sha256(path.read_bytes()).digest() == hashlib.sha256(other.read_bytes()).digest()', 'True'),
            ('shell: bash\n    steps:', 'shell: sh\n    steps:'),
            ('mkdir assets', 'scripts/untrusted.sh\n          mkdir assets'),
        )
        for old, new in cases:
            with self.subTest(old=old):
                self.assertIn(old, text)
                with self.assertRaises(AssertionError):
                    validate(text.replace(old, new, 1))


if __name__ == "__main__":
    unittest.main()
