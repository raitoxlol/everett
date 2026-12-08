import os


BASE_ENV = {key: value for key, value in os.environ.items()
            if key not in ("CLAUDECODE", "CLAUDE_CONFIG_DIR") and not key.startswith("CLAUDE_CODE_")}
