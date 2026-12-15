FROM refract-bench:current
WORKDIR /app
RUN mkdir -p /logs/verifier /logs/agent /logs/artifacts \
    && git config --system --add safe.directory /app \
    && git init -q /app \
    && git -C /app config --local user.name "Bench Seed" \
    && git -C /app config --local user.email "seed@example.invalid" \
    && git -C /app commit -q --allow-empty -m "Initial commit" \
    && chmod -R a+rwX /app
