FROM python:3.12.12-slim@sha256:f3fa41d74a768c2fce8016b98c191ae8c1bacd8f1152870a3f9f87d350920b7c

ENV PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1 \
    LOCALVAULT_ROOT=/run-data/vaultroot

WORKDIR /opt/lvault
COPY pyproject.toml ./
COPY src ./src
RUN python -m pip install --no-cache-dir --disable-pip-version-check \
      PyYAML==6.0.3 numpy==2.2.6 onnxruntime==1.22.1 tokenizers==0.21.1 \
    && python -m pip install --no-cache-dir --disable-pip-version-check --no-deps .

RUN groupadd --gid 10001 lvtest \
    && useradd --uid 10001 --gid 10001 --no-create-home lvtest \
    && groupadd --gid 10002 lvdenied \
    && useradd --uid 10002 --gid 10002 --no-create-home lvdenied

COPY tests/issue8/run_e2e.py tests/issue8/embedder.py /opt/issue8/
COPY tests/issue8/corpus.json tests/issue8/model-manifest.json /opt/issue8/
RUN chmod 0555 /opt/issue8/run_e2e.py /opt/issue8/embedder.py

ENTRYPOINT ["python", "/opt/issue8/run_e2e.py"]
