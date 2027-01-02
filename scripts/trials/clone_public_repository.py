#!/usr/bin/env python3
import sys

from trial import Trial, add_git_tools, arguments, isolated_without_internet

ABOUT = """A chat starts with a public repository of the real GitHub, without an access token.
For one that is missing, it says where to add a token. Needs the internet."""

ON_PROMPT = r"""say "$(/usr/bin/git log --oneline -1 | /usr/bin/tr -d '"\\\n');" """


def main():
    given = arguments(ABOUT, ("package", "the package to try"))
    with Trial(ON_PROMPT) as trial:
        trial.serve(given.package)
        client = trial.connect(given.package_protocol)
        _, no_group = trial.set_up(client)
        isolated_without_internet(client, no_group)
        tool = add_git_tools(client, {"fetch": "allow", "push": "deny", "delete": "deny"})

        def start(name):
            client = trial.connect(given.package_protocol)
            address = f"https://github.com/octocat/{name}"
            chat = client.start_chat(repository={"tool": tool, "address": address})
            client.prompt(chat, "look")
            return client, chat

        public, _ = start("Hello-World")
        missing, chat = start("made-up-and-missing")
        is_cloned = public.until(lambda: public.all_of("repository_cloned"), 60)
        trial.check("a public repository is cloned without a token", is_cloned)
        has_ended = public.until(lambda: public.all_of("turn_ended"), 60)
        trial.check("the agent works in it", has_ended and "7fd1a60" in public.said())
        paused = lambda: missing.all_of("chat_paused")
        missing.until(paused, 60)
        reason = "has no access token. Add one on the Tools page"
        trial.check("a missing one names the Tools page", reason in str(paused()))
        missing.ask({"clone_again": {"chat": chat}})
        trial.check("a second try runs", missing.until(lambda: len(paused()) > 1, 60))
        return trial.end()


sys.exit(main())
