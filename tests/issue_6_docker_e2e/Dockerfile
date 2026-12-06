FROM python:3.12-slim

ENV PIP_DISABLE_PIP_VERSION_CHECK=1 \
    PIP_NO_CACHE_DIR=1 \
    PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1 \
    LOCALVAULT_ROOT=/e2e/workspace/vault

WORKDIR /opt/issue6
COPY pyproject.toml ./pyproject.toml
COPY src ./src
COPY driver.py fixture_data.py ./
RUN python -m pip install --no-cache-dir .

ENTRYPOINT ["python", "/opt/issue6/driver.py"]
