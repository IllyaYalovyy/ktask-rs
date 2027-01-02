# Telegram

Use **one bot per host** in the same private group. The bot name selects the host.
Everyone in the group can read project updates. Only the account you pair can
give commands.

## Set up a host

1. Check that `ktask-mk4 --version` shows 0.34 or later. Run `ktask-mk4 projects`.
   If your project is missing, run `ktask-mk4 init /path/to/repository`.
2. In Telegram, open [@BotFather](https://t.me/BotFather), tap **Start**, and
   send `/newbot`. Choose a display name and a unique username ending in `bot`,
   such as `DeskBuildBot`. Copy the token BotFather gives you.
3. Use **New Group** in Telegram or open an existing private group. Tap the group
   name, choose **Add Members**, search for the bot's username and add it. Allow
   it to send messages. Leave group privacy on.
4. Run `ktask-mk4 telegram setup` on this host. Paste the token at the hidden
   prompt and press Enter. Choose which projects to share. Copy the entire
   `/pair@…` line the terminal prints and send it in the group as yourself.
   **Keep the token out of the chat.**
5. Check the account, group and projects shown in the terminal. Type `yes`.
   The bot starts immediately. Send `/projects@DeskBuildBot` in the group,
   using your bot's username, to see the project names to use in commands.

Repeat on the next host with a different bot. Open `ktask-mk4` as usual.
All windows on a host share one bot. It stays online after you close them.
After `ktask-mk4 shutdown` or a reboot, opening the first window or running the
queue reconnects it. To disconnect and forget the saved token, run
`ktask-mk4 telegram off`. Run setup again to change the chat or projects.

## Send reports to a channel

Add the bot as a channel administrator with **Post Messages** permission.
In step 4 use `ktask-mk4 telegram setup --channel`. Send the first pairing
message in the group. Publish the second as a new channel post. Confirm both
destinations in the terminal. Ask questions and give commands in the group.

## Work in the group

Replace `DeskBuildBot` with your bot's username and `app` with a project from
`/projects@DeskBuildBot`. Use `/ask` for a read-only answer and `/say` to
give the Lead instructions.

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
