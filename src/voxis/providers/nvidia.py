"""NVIDIA NIM API (`integrate.api.nvidia.com/v1`), OpenAI-compatible.

Spec `nvidia:<model>`, e.g. `nvidia:nvidia/nemotron-3.5-super-vl-120b-a12b`.
"""

from __future__ import annotations

from .openai_compatible import OpenAICompatibleProvider

BASE_URL = "https://integrate.api.nvidia.com/v1"
KEY_ENV = "NVIDIA_API_KEY"


class NvidiaProvider(OpenAICompatibleProvider):
    vendor = "nvidia"

    def headers(self) -> dict[str, str]:
        if not self._key:
            from .base import ProviderError

            raise ProviderError(f"no NVIDIA API key (set {KEY_ENV})")
        return super().headers()


def create(model: str, config) -> NvidiaProvider:
    return NvidiaProvider(model, config.api_key("nvidia"), config.base_url("nvidia") or BASE_URL)
