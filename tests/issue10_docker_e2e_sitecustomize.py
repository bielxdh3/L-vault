"""Install an empty Gmail API response only in the isolated E2E container."""

from __future__ import annotations

import os


if os.environ.get("ISSUE10_E2E_STUB_GMAIL_API") == "1":
    from localvault import gmail_api

    class _SyntheticRequest:
        def execute(self):
            return {"messages": []}

    class _SyntheticMessages:
        def list(self, **_kwargs):
            return _SyntheticRequest()

    class _SyntheticUsers:
        def messages(self):
            return _SyntheticMessages()

    class _SyntheticGmailService:
        def users(self):
            return _SyntheticUsers()

    def _synthetic_gmail_api_service(_credentials_file, _token_file):
        return _SyntheticGmailService()

    gmail_api._service = _synthetic_gmail_api_service
