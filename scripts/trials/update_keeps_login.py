#!/usr/bin/env python3
import sys
import time

from trial import LOGIN, Trial, arguments

ABOUT = """Updates Runtime while a sandboxed agent is in the middle of a turn. The turn goes on,
the login stays as it is, and the agent never sees it."""

ON_PROMPT = r"""
      case $line in *"wait for me"*) while [ ! -e "$HOME/go" ]; do /bin/sleep 0.05; done ;; esac
      grep -rqE "made-up-(id|access|refresh)" "$login" && say "SEES A LOGIN;"
      say "done;" """


def main():
    given = arguments(ABOUT, ("old", "the package to update from"), ("new", "the package to try"))
    with Trial(ON_PROMPT) as trial:
        trial.serve(given.old)
        client = trial.connect(given.old_protocol)
        account, _ = trial.set_up(client)
        chat = client.start_chat()
        client.prompt(chat, "wait for me")
        trial.check("the agent of the old version is in its turn", client.until(client.is_running, 60))
        trial.crash()

        trial.serve(given.new)
        client = trial.connect(given.new_protocol)
        client.ask("list_harnesses")
        client.ask({"follow": {"chat": chat, "from": "start"}})
        time.sleep(5)
        client.ask("list_harnesses")
        (trial.home / "go").touch()
        ended = lambda: client.all_of("turn_ended")
        trial.check("its turn ends", client.until(lambda: len(ended()) == 1, 60))
        trial.check("it was not started again", len(client.all_of("agent_starting")) == 1)
        client.prompt(chat, "go on")
        trial.check("the next turn ends", client.until(lambda: len(ended()) == 2, 90))
        is_finished = [turn["outcome"] for turn in ended()] == ["finished", "finished"]
        trial.check("both turns finished", is_finished)
        is_hidden = "done" in client.said() and "SEES" not in client.said()
        trial.check("no agent could read the login", is_hidden)
        logins = list((trial.data / "logins").glob("*/auth.json"))
        places = [login.parent.name for login in logins]
        trial.check("the login is in one place", places == [f"{account}-hidden-sandboxed"])
        trial.check("the login is unchanged", [it.read_text() for it in logins] == [LOGIN])
        return trial.end()


sys.exit(main())
