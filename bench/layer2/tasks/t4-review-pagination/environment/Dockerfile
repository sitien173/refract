FROM refract-bench:current
WORKDIR /app
COPY seed/ /app/
RUN mkdir -p /logs/verifier /logs/agent /logs/artifacts \
    && git config --system --add safe.directory /app \
    && git init -q -b main /app \
    && git -C /app config --local user.name "Bench Seed" \
    && git -C /app config --local user.email "seed@example.invalid" \
    && git -C /app config --local refract.plans.tracking untracked \
    && git -C /app add -A \
    && git -C /app commit -q -m "Initial commit" \
    && chmod -R a+rwX /app
