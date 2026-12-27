# Ollama: a way to start the Mac app's server without its password window

DRAFT, not posted. Target: `ollama/ollama`. Evidence: Ollama 0.40.26 in an account with no Ollama before it, on macOS 27.3, on 28 December 2026: `~/.ollama/logs/app.log` and the processes.

**What happens.** When `/usr/local/bin/ollama` is missing, the app asks for the user's password at its start, to link its command there. It starts its server only once the window is answered. With nobody at the screen, `http://127.0.0.1:11434` stays silent. The `hidden` argument hides the app's own window, not this one. When the window is answered later, the app also ends an `ollama serve` that something else started ("stopped external ollama process"), and with it a model download that runs there.

**Why it is a problem.** A program that installs Ollama for its user needs the server, not the command. It waits for a window it did not open and cannot answer.

**Ask.** Start the server first and ask for the link afterwards, or a setting that leaves the link out.

**What EVY does.** It installs the app and never opens it: `config/install/evy-start-server.sh` runs `ollama serve` from the app's own program, as EVY does with an Ollama it finds. The app's icon is not in the menu bar until the user opens the app. When the app starts its server without asking, EVY can open it again in `config/install/ollama.json`.
