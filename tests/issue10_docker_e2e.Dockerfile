FROM python:3.12-slim-bookworm

ENV PIP_DISABLE_PIP_VERSION_CHECK=1 \
    PIP_NO_CACHE_DIR=1 \
    PIP_ROOT_USER_ACTION=ignore \
    PYTHONDONTWRITEBYTECODE=1 \
    PYTHONPATH=/app/src:/app

WORKDIR /app
COPY pyproject.toml ./pyproject.toml
COPY src ./src
RUN ["python", "-c", "import pathlib, subprocess, sys, tomllib; deps=tomllib.loads(pathlib.Path('pyproject.toml').read_text())['project']['dependencies']; subprocess.run([sys.executable, '-m', 'pip', 'install', '--no-cache-dir', *deps], check=True)"]
COPY issue10_docker_e2e.py /app/issue10_docker_e2e.py
COPY issue10_docker_e2e_sitecustomize.py /app/sitecustomize.py
RUN mkdir -p /data && chown 10001:10001 /data
USER 10001:10001
ENTRYPOINT ["python", "/app/issue10_docker_e2e.py"]
