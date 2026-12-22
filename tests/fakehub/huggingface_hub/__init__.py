import hashlib
import os
from types import SimpleNamespace

from .errors import EntryNotFoundError

ROOT = os.environ["FAKE_HUB"]


def fail(step):
    p = os.path.join(ROOT, f"fail-{step}")
    if os.path.exists(p):
        os.remove(p)
        raise ConnectionError(f"the connection broke ({step})")


def head():
    h = hashlib.sha1()
    for d, _, fs in sorted(os.walk(os.path.join(ROOT, "files"))):
        for f in sorted(fs):
            h.update(open(os.path.join(d, f), "rb").read())
    return h.hexdigest()


def path_of(name):
    return os.path.join(ROOT, "files", name)


class CommitOperationAdd:
    def __init__(self, path_in_repo, path_or_fileobj):
        self.path, src = path_in_repo, path_or_fileobj
        self.data = src if isinstance(src, bytes) else open(src, "rb").read()


class HfApi:
    def __init__(self, token=None):
        assert token

    def repo_info(self, repo, repo_type):
        return SimpleNamespace(sha=head())

    def create_commit(self, repo, ops, repo_type, parent_commit, commit_message):
        fail("before-commit")
        assert parent_commit == head(), "the dataset changed meanwhile"
        for o in ops:
            os.makedirs(os.path.dirname(path_of(o.path)), exist_ok=True)
            open(path_of(o.path), "wb").write(o.data)
        with open(os.path.join(ROOT, "commits"), "a") as f:
            f.write(commit_message + "\n")
        fail("after-commit")

    def get_paths_info(self, repo, paths, repo_type):
        return [SimpleNamespace(path=p, size=os.path.getsize(path_of(p))) for p in paths if os.path.exists(path_of(p))]


def hf_hub_download(repo, name, repo_type, token, revision=None, force_download=False):
    if not os.path.exists(path_of(name)):
        raise EntryNotFoundError(name)
    return path_of(name)
