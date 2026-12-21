FROM python:3.12-slim
WORKDIR /app
COPY requirements.txt .
RUN pip install --no-cache-dir -r requirements.txt
COPY worker.py row_selectors.py row_recovery.py test_worker.py ./
ENV BIND=0.0.0.0 HOME=/tmp PYTHONDONTWRITEBYTECODE=1 OPENBLAS_NUM_THREADS=1
USER 10001
RUN python -m unittest
CMD ["python", "worker.py"]
