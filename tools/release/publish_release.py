"""Publish the Windows and macOS artifacts from the same successful Actions run."""

import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

import layout

def windows_signed(status: str, package_digest: str) -> bool:
    state, _, digest = status.partition(':')
    if state not in {'signed', 'unsigned'} or f'sha256:{digest}' != package_digest:
        raise ValueError('missing or mismatched Windows package signing status')
    return state == 'signed'


def signing_policy_footer(repo: str, signed: bool) -> str:
    windows = 'signed with SignPath' if signed else 'unsigned'
    return (
        '### Code signing policy\n\n'
        'Free code signing provided by [SignPath.io](https://about.signpath.io), '
        'certificate by [SignPath Foundation](https://signpath.org).\n\n'
        f'**Status:** The Windows executables are {windows}. '
        'The macOS app is not notarized by Apple and does not carry a Developer ID signature.\n\n'
        f'See [CODE_SIGNING_POLICY.md](https://github.com/{repo}/blob/main/CODE_SIGNING_POLICY.md) '
        'for team roles, signed binaries and privacy details.\n'
    )


def append_signing_policy(text: str, repo: str, *, signed: bool) -> str:
    footer = signing_policy_footer(repo, signed)
    section = r'^### Code signing policy[ \t]*\r?\n.*?(?=^#{1,3} |\Z)'
    if re.search(section, text, re.M | re.S):
        return re.sub(section, lambda m: footer + ('\n' if m.end() < len(text) else ''), text,
                      flags=re.M | re.S)
    return (text.rstrip() + '\n\n' + footer) if text.strip() else footer


def release_notes_args(note_file: Path, repo: str, signed: bool, tmp: Path) -> list[str]:
    if note_file.is_file():
        body = tmp / 'notes.md'
        body.write_text(
            append_signing_policy(note_file.read_text(encoding='utf-8'), repo, signed=signed),
            encoding='utf-8',
            newline='\n',
        )
        return ['--notes-file', str(body)]
    return ['--generate-notes', '--notes', signing_policy_footer(repo, signed)]


def gh(*args):
    return subprocess.check_output(['gh', *args], text=True, encoding='utf-8')


def checked_files(folder, version):
    files = {}
    for name in (layout.zip_name(version), layout.dmg_name(version)):
        package = folder / name
        checksum = folder / (name + '.sha256')
        if package.stat().st_size == 0:
            raise ValueError(f'empty package: {package}')
        with package.open('rb') as stream:
            digest = hashlib.file_digest(stream, 'sha256').hexdigest()
        if checksum.read_text(encoding='ascii').splitlines() != [f'{digest} *{name}']:
            raise ValueError(f'checksum mismatch: {checksum}')
        files[package] = 'sha256:' + digest
        files[checksum] = 'sha256:' + hashlib.sha256(checksum.read_bytes()).hexdigest()
    if set(folder.iterdir()) != set(files):
        raise ValueError(f'unexpected files in {folder}')
    return files


def publish(folder):
    repo = os.environ['GITHUB_REPOSITORY']
    sha = os.environ['GITHUB_SHA']
    ref = os.environ['GITHUB_REF']
    version = layout.version()
    tag = 'v' + version
    if not re.fullmatch(r'(0|[1-9]\d*)(\.(0|[1-9]\d*)){2}', version):
        raise ValueError('expected a stable semantic version')
    if (repo != 'pastorius9/grainy-rs' or os.environ['GITHUB_EVENT_NAME'] != 'push'
            or ref not in {f'refs/tags/{tag}', f'refs/heads/release/{tag}'}):
        raise ValueError('release ref does not match this build')
    files = checked_files(folder, version)
    signed = windows_signed(os.environ.get('WINDOWS_PACKAGE_STATUS', ''), files[folder / layout.zip_name(version)])
    api = 'repos/' + repo
    releases = [item for page in json.loads(gh('api', '--paginate', '--slurp', api + '/releases?per_page=100'))
                for item in page]
    release = next((item for item in releases if item['tag_name'] == tag), None)
    if not release or release['draft']:
        for item in releases:
            old = re.fullmatch(r'v(\d+)\.(\d+)\.(\d+)', item['tag_name'])
            if (not item['draft'] and not item['prerelease'] and old
                    and tuple(map(int, old.groups())) > tuple(map(int, version.split('.')))):
                raise ValueError(f'a newer stable release already exists: {item["tag_name"]}')

    if ref.startswith('refs/heads/'):
        branch = ref.removeprefix('refs/')
        if json.loads(gh('api', f'{api}/git/ref/{branch}'))['object']['sha'] != sha:
            raise ValueError('the release branch has moved since this build')
    tags = json.loads(gh('api', f'{api}/git/matching-refs/tags/{tag}'))
    if not any(item['ref'] == f'refs/tags/{tag}' for item in tags):
        gh('api', '--method', 'POST', f'{api}/git/refs', '-f', f'ref=refs/tags/{tag}', '-f', f'sha={sha}')
    if json.loads(gh('api', f'{api}/commits/{tag}'))['sha'] != sha:
        raise ValueError(f'{tag} belongs to another commit')

    if not release:
        note_file = Path(__file__).resolve().parents[2] / 'docs' / 'releases' / f'{version}.md'
        with tempfile.TemporaryDirectory() as tmp:
            notes = release_notes_args(note_file, repo, signed, Path(tmp))
            gh('release', 'create', tag, '--repo', repo, '--draft', '--verify-tag',
               '--title', f'Grainy RS {version}', *notes)
        release_id = gh('release', 'view', tag, '--repo', repo, '--json', 'databaseId',
                        '--jq', '.databaseId').strip()
        release = json.loads(gh('api', f'{api}/releases/{release_id}'))
    if release['prerelease']:
        raise ValueError('a prerelease with this tag already exists')
    release_url = f'{api}/releases/{release["id"]}'
    expected = {path.name: digest for path, digest in files.items()}
    remote = {asset['name']: asset['digest'] for asset in release['assets']}
    if any(expected.get(name) != digest for name, digest in remote.items()):
        raise ValueError('existing release assets differ from this build')
    missing = [str(path) for path in files if path.name not in remote]
    if missing:
        if not release['draft']:
            raise ValueError('published release has different assets')
        gh('release', 'upload', tag, '--repo', repo, *missing)
    uploaded = json.loads(gh('api', release_url))['assets']
    if {asset['name']: asset['digest'] for asset in uploaded if asset['state'] == 'uploaded'} != expected:
        raise ValueError('uploaded checksums differ from local artifacts')
    body = release.get('body') or ''
    notes = append_signing_policy(body, repo, signed=signed)
    if release['draft'] or notes.rstrip() != body.rstrip():
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'notes.md'
            path.write_text(notes, encoding='utf-8', newline='\n')
            flags = ['--draft=false', '--latest'] if release['draft'] else []
            gh('release', 'edit', tag, '--repo', repo, '--notes-file', str(path), *flags)
    published = json.loads(gh('api', release_url))
    if published['draft'] or published['prerelease']:
        raise ValueError('publication did not complete')
    print(published['html_url'])


if __name__ == '__main__':
    publish(Path(sys.argv[1]))
