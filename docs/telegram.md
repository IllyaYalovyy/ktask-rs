# Telegram

Use one bot per ktask-mk4 installation. Put all the bots in the same private group.
Each bot reports on its own projects, and its username selects the host. For example,
`/status@DeskBuildBot app` and `/status@LabBuildBot app` can refer to different copies
of the same project. The listeners need outbound HTTPS only.

## Set up a host

1. Create a bot with [BotFather](https://t.me/BotFather) and add it to the group.
   Leave [group privacy](https://core.telegram.org/bots/faq#what-messages-will-my-bot-get)
   on. Use a fresh bot for each installation. Two listeners with the same token would
   [acknowledge each other's messages](https://core.telegram.org/bots/api#getupdates).
   A webhook on the bot also prevents polling.
2. Keep the token in a secret store. Pipe just the token to the command on standard
   input. These examples use a password store entry called `telegram/desk`. Keep the
   token out of project files, shell arguments, and agent environments.
3. Run `pass show telegram/desk | ktask-mk4 telegram --identify`. Send
   `/help@DeskBuildBot` in the group from your own Telegram account. Match the
   chat and sender IDs printed on the host to your message. Verify every owner's
   numeric ID before granting access. This mode consumes updates without acting on
   them. Stop it with Ctrl+C.
4. Write `telegram.yaml` in `$KTASK_MK4_HOME` (normally
   `~/.local/state/ktask-mk4`). Substitute your bot username without @, chat ID,
   owner IDs and project names from `ktask-mk4 projects`.

   ```yaml
   bot: DeskBuildBot
   chat: -1001234567890
   owners: [123456789]
   projects:
     app: mobile-app
     site: Company Website
   ```

5. Run `pass show telegram/desk | ktask-mk4 telegram` and leave it running.
   Send `/projects@DeskBuildBot` to verify the aliases. Repeat on each host with
   its own bot. For unattended operation supervise the foreground command and
   supply fresh standard input at each start. Restart it after changing the settings.
   `ktask-mk4 shutdown` also stops this listener.

Only the listed projects are shared. Everyone who can read the chat can see task
titles, status, failure reasons and answers. Use a trusted group. Only the listed
owners can issue commands, and **each owner can queue work and trigger delivery**
under the project's existing settings. The listener ignores other chats, unaddressed
messages, edits, forwards, anonymous posts and other bots. Commands expire after
ten minutes. The settings and listener database stay on this host. Questions and
answers are recorded with the project's operator turns and can travel in exports.

## Send reports to a channel

By default reports and replies go to the group. To share reports in a channel,
grant each bot permission to post there. While running `--identify`, publish a new
channel post to find its chat ID. Add `reports: -1009876543210` to the top level
of each host's settings, using that ID. Keep `chat` set to a group, such as the
channel's discussion group, or a private bot chat. Replies go there. Channel
[posts can lack a sender](https://core.telegram.org/bots/api#message), so they
cannot authorize changes.

The first report shows the current situation. Later reports summarize changes
including blocked tasks, failures, pauses, deliveries and new work. Quick changes
can appear together. Long reports are shortened, with changed blockers and
failures first. Use a task number in a question for details. After an outage
the listener checks the current state again and retries unsent replies. If it
stopped during a command, check the project before repeating that command.

## Work in the group

Use the bot's actual username and the alias on the left in `projects`.

| Send | What happens |
| --- | --- |
| `/help@DeskBuildBot` | List commands. |
| `/projects@DeskBuildBot` | List shared project aliases on this host. |
| `/status@DeskBuildBot app` | Show the runner, queue and Incoming without calling a model. |
| `/ask@DeskBuildBot app Why is #12 waiting?` | Ask the operator about the queue, recent history or named tasks. |
| `/add@DeskBuildBot app Improve search` | Queue a task with the usual defaults. Put its goal on subsequent lines. |
| `/say@DeskBuildBot app 12 Use the public library` | Send instructions to the Lead in the task's Discussion. |
| `/say@DeskBuildBot app project Prioritize offline use` | Send instructions to the Lead in the project Discussion. |
| `/promote@DeskBuildBot app 12` | Move an Incoming item into the queue. |
| `/demote@DeskBuildBot app 12` | Return a waiting task to Incoming. |
| `/first@DeskBuildBot app 12` | Move a ready task to the front if its dependencies allow it. |
| `/retry@DeskBuildBot app 12` | Queue a blocked or failed task again with its existing work. |
| `/pause@DeskBuildBot app` | Ask the runner to pause. |
| `/run@DeskBuildBot app` | Start or resume the queue in the background. |

The operator answers one question at a time while reports and commands continue.
An answer can suggest a command. Only an explicit command from an owner can
change a project. Use `/say` when you want the Lead to act on instructions.
