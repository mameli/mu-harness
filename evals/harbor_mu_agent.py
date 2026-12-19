"""Harbor agent adapter for mu-harness (`mu`).

Usage with Harbor:
    PYTHONPATH=evals harbor run \\
        --dataset terminal-bench@2.0 \\
        --agent harbor_mu_agent:MuAgent \\
        --model openrouter/deepseek/deepseek-chat \\
        --n-concurrent 2
"""

from __future__ import annotations

import json
import os
import shlex
import uuid
from pathlib import PurePosixPath
from typing import Literal, override

from pydantic import Field

from harbor.agents.capabilities import AgentCapabilities
from harbor.agents.installed.base import BaseInstalledAgent, with_prompt_template
from harbor.agents.options import InstalledAgentOptions
from harbor.environments.base import BaseEnvironment
from harbor.models.agent.context import AgentContext

_MU_REPO = "mameli/mu-harness"
_REMOTE_CONFIG_ROOT = PurePosixPath("/tmp/harbor-mu-config")

_CUSTOM_PROVIDERS: dict[str, tuple[str, str]] = {
    "deepseek": ("https://api.deepseek.com/v1", "DEEPSEEK_API_KEY"),
    "openai": ("https://api.openai.com/v1", "OPENAI_API_KEY"),
}


class MuOptions(InstalledAgentOptions):
    reasoning_effort: Literal["off", "low", "medium", "high"] | None = Field(
        default=None,
        description="Reasoning effort passed to `mu --reasoning`.",
    )
    bash_timeout: int | None = Field(
        default=120,
        ge=1,
        description="Per-command timeout in seconds passed to `mu --bash-timeout`.",
    )
    local_binary: str | None = Field(
        default=None,
        description="Optional path to a local Linux `mu` binary to upload into the container instead of downloading from GitHub Releases.",
    )


class MuAgent(BaseInstalledAgent):
    capabilities = AgentCapabilities(
        reasoning_effort=True,
    )

    options_model = MuOptions
    options: MuOptions

    _JSONL_FILENAME = "mu.jsonl"
    _STDERR_FILENAME = "mu.stderr.log"

    @staticmethod
    @override
    def name() -> str:
        return "mu"

    @override
    def get_version_command(self) -> str | None:
        return "mu --version"

    @override
    def parse_version(self, stdout: str) -> str:
        return stdout.strip().splitlines()[-1].strip()

    @override
    async def install(self, environment: BaseEnvironment) -> None:
        if self.options.local_binary:
            await environment.upload_file(self.options.local_binary, "/usr/local/bin/mu")
            await self.exec_as_root(
                environment, command="chmod +x /usr/local/bin/mu && mu --version"
            )
            return

        await self.ensure_system_dependencies(environment, ("curl",))

        if self._version and self._version != "latest":
            tag = (
                self._version
                if self._version.startswith("v")
                else f"v{self._version}"
            )
            base_url = f"https://github.com/{_MU_REPO}/releases/download/{tag}"
        else:
            base_url = f"https://github.com/{_MU_REPO}/releases/latest/download"

        install_cmd = (
            "set -euo pipefail; "
            'ARCH="$(uname -m)"; '
            'case "$ARCH" in '
            "x86_64) TARGET=x86_64-unknown-linux-gnu ;; "
            "aarch64|arm64) TARGET=aarch64-unknown-linux-gnu ;; "
            '*) echo "Unsupported arch: $ARCH" >&2; exit 1 ;; '
            "esac; "
            f'URL="{base_url}/mu-${{TARGET}}.tar.gz"; '
            'curl -fsSL "$URL" | tar -xz -C /usr/local/bin mu && '
            "chmod +x /usr/local/bin/mu && "
            "mu --version"
        )
        await self.exec_as_root(environment, command=install_cmd)

    def _resolve_provider_and_env(self) -> tuple[str, str, dict[str, str], str | None]:
        """Return (mu_model_arg, extra_flags, env_vars, optional_config_toml)."""
        if not self.model_name or "/" not in self.model_name:
            raise ValueError(
                "Model name must be in the format provider/model (e.g. openrouter/deepseek/deepseek-chat)"
            )

        provider = self.model_name.split("/", 1)[0]
        env: dict[str, str] = {}

        if provider == "openrouter":
            api_key = os.environ.get("OPENROUTER_API_KEY")
            if not api_key:
                raise ValueError("OPENROUTER_API_KEY is not set in the host environment")
            env["OPENROUTER_API_KEY"] = api_key
            return self.model_name, "--no-config", env, None

        if provider in _CUSTOM_PROVIDERS:
            base_url, env_name = _CUSTOM_PROVIDERS[provider]
            api_key = os.environ.get(env_name)
            if not api_key:
                raise ValueError(f"{env_name} is not set in the host environment")
            env[env_name] = api_key
            env["XDG_CONFIG_HOME"] = _REMOTE_CONFIG_ROOT.as_posix()
            config_toml = (
                f"[providers.{provider}]\n"
                f'base_url = "{base_url}"\n'
                'wire = "openai-chat-completions"\n'
                f'api_key_env = "{env_name}"\n'
            )
            return self.model_name, "", env, config_toml

        raise ValueError(
            f"Unsupported provider '{provider}' for MuAgent. "
            "Use openrouter/<vendor>/<model>, deepseek/<model>, or openai/<model>."
        )

    @override
    @with_prompt_template
    async def run(
        self,
        instruction: str,
        environment: BaseEnvironment,
        context: AgentContext,
    ) -> None:
        mu_model, config_flag, env, config_toml = self._resolve_provider_and_env()

        if config_toml is not None:
            config_dir = _REMOTE_CONFIG_ROOT / "mu-harness"
            config_path = config_dir / "config.toml"
            await self.exec_as_agent(
                environment,
                command=(
                    f"mkdir -p {shlex.quote(config_dir.as_posix())} && "
                    f"printf %s {shlex.quote(config_toml)} > {shlex.quote(config_path.as_posix())}"
                ),
            )

        flags: list[str] = [
            "--model",
            shlex.quote(mu_model),
            "--no-session",
            "--jsonl",
        ]
        if config_flag:
            flags.append(config_flag)
        if self.options.reasoning_effort:
            flags.extend(["--reasoning", shlex.quote(self.options.reasoning_effort)])
        if self.options.bash_timeout:
            flags.extend(["--bash-timeout", str(self.options.bash_timeout)])

        jsonl_path = self.environment_logs_dir / self._JSONL_FILENAME
        stderr_path = self.environment_logs_dir / self._STDERR_FILENAME

        # Pass prompt via env var -> stdin to keep it out of process argv.
        shell_var = f"mu_instruction_{uuid.uuid4().hex}"
        env_var = shell_var.upper()
        env[env_var] = instruction

        command = (
            f'{shell_var}="${env_var}"; '
            f"unset {env_var}; "
            f'printf "%s" "${shell_var}" | mu {" ".join(flags)} '
            f"> {shlex.quote(str(jsonl_path))} "
            f"2> {shlex.quote(str(stderr_path))}"
        )

        try:
            await self.exec_as_agent(environment, command=command, env=env)
        finally:
            self._populate_metrics(context)

    def _populate_metrics(self, context: AgentContext) -> None:
        local_jsonl = self.logs_dir / self._JSONL_FILENAME
        if not local_jsonl.exists():
            return

        total_in = 0
        total_out = 0
        turns = 0
        tool_calls = 0

        for line in local_jsonl.read_text(encoding="utf-8", errors="replace").splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                event = json.loads(line)
            except json.JSONDecodeError:
                continue
            etype = event.get("type")
            if etype == "meter":
                total_in += int(event.get("input_tokens", 0))
                total_out += int(event.get("output_tokens", 0))
                turns += 1
            elif etype == "tool_call":
                tool_calls += 1

        if turns > 0:
            context.n_input_tokens = total_in
            context.n_output_tokens = total_out
            context.metadata = {
                "turns": turns,
                "tool_calls": tool_calls,
            }
