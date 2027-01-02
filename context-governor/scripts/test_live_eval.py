#!/usr/bin/env python3
"""Which key live_eval.py sends to its provider. Run: python3 scripts/test_live_eval.py"""

import contextlib
import io
import os
import sys
import types
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).parent))
import live_eval  # noqa: E402


class ProviderKey(unittest.TestCase):
    def ask(self, environment):
        """Ask one question with a stand-in client, and return the answer and the client's settings."""
        clients = []

        def client(**settings):
            clients.append(settings)
            answer = types.SimpleNamespace(message=types.SimpleNamespace(content="an answer"))
            create = mock.Mock(return_value=types.SimpleNamespace(choices=[answer]))
            completions = types.SimpleNamespace(create=create)
            return types.SimpleNamespace(chat=types.SimpleNamespace(completions=completions))

        package = types.SimpleNamespace(OpenAI=client)
        with (
            mock.patch.dict(sys.modules, {"openai": package}),
            mock.patch.dict(os.environ, environment, clear=True),
            contextlib.redirect_stderr(io.StringIO()) as errors,
        ):
            answer = live_eval.ask_deepseek("context", "question")
        return answer, clients, errors.getvalue()

    def test_another_provider_s_key_is_not_used(self):
        answer, clients, errors = self.ask({"OPENAI_API_KEY": "key-of-another-provider"})
        self.assertIsNone(answer)
        self.assertEqual(clients, [])
        self.assertIn("DEEPSEEK_API_KEY", errors)

    def test_the_provider_s_own_key_is_used(self):
        answer, clients, _ = self.ask(
            {"OPENAI_API_KEY": "key-of-another-provider", "DEEPSEEK_API_KEY": "own-key"}
        )
        self.assertEqual(answer, "an answer")
        self.assertEqual([client["api_key"] for client in clients], ["own-key"])


if __name__ == "__main__":
    unittest.main()
