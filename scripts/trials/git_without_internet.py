#!/usr/bin/env python3
import sys

from trial import Trial, add_git_tools, arguments, isolated_without_internet

ABOUT = """A sandboxed chat without internet uses the real GitHub and GitLab through Runtime's
proxy, without any login. What its group may not do is refused. Needs the internet."""

ON_PROMPT = r"""
      try() { if "$@" > said 2>&1; then say "ok;"; else say "$(/usr/bin/tail -c 300 said | /usr/bin/tr -d '"\\\n');"; fi; }
      git() { GIT_TERMINAL_PROMPT=0 /usr/bin/git -c user.name=Sam -c user.email=sam@example.com "$@"; }
      case ${line##*'"text": "'} in
        github*) try git clone -q https://github.com/octocat/Hello-World.git hub ;;
        gitlab*) try git clone -q --depth 1 https://gitlab.com/gitlab-org/gitlab-test.git lab ;;
        ssh*) try git ls-remote git@github.com:octocat/Hello-World.git ;;
        fetch*) try git -C hub fetch -q ;;
        remote*) say "$(git -C hub remote -v | /usr/bin/head -1 | /usr/bin/tr -d '\n\t');" ;;
        push*) try git -C hub push origin HEAD:refs/heads/made-up ;;
        missing*) try git ls-remote https://github.com/octocat/made-up-and-missing.git ;;
        other*) try git ls-remote https://codeberg.org/forgejo/forgejo.git ;;
        plain*) try env http_proxy= https_proxy= HTTP_PROXY= HTTPS_PROXY= git ls-remote http://github.com/octocat/Hello-World.git ;;
        *) say "unmatched;" ;;
      esac"""


def main():
    given = arguments(ABOUT, ("package", "the package to try"))
    with Trial(ON_PROMPT) as trial:
        trial.serve(given.package)
        client = trial.connect(given.package_protocol)
        _, no_group = trial.set_up(client)
        isolated_without_internet(client, no_group)
        add_git_tools(client, {"fetch": "deny", "push": "deny", "delete": "deny"})
        chat = client.start_chat()

        def does(work, what, is_good):
            before, turns = len(client.said()), len(client.all_of("turn_ended")) + 1
            client.prompt(chat, work)
            has_ended = client.until(lambda: len(client.all_of("turn_ended")) == turns, 90)
            said = client.said()[before:]
            trial.check(f"{what}: {said[-400:]}", has_ended and is_good(said))

        is_ok = lambda said: said == "ok;"
        does("github", "clones from the real GitHub", is_ok)
        does("gitlab", "clones from the real GitLab", is_ok)
        does("ssh", "an SSH address goes the same way", is_ok)
        does("fetch", "fetches", is_ok)
        address = "https://github.com/octocat/Hello-World.git"
        does("remote", "the address stays the real one", lambda said: address in said)
        does("push", "a push is refused with a reason", lambda said: "push" in said)
        does("missing", "a missing repository says no more", lambda said: "no repository" in said)
        does("other", "another Git server stays closed", lambda said: "fatal" in said)
        does("plain", "nothing goes without encryption", lambda said: "fatal" in said)
        return trial.end()


sys.exit(main())
