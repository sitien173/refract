FROM refract-bench:current
RUN mkdir -p /logs/verifier /logs/agent /logs/artifacts \
    && git config --system --add safe.directory /app
COPY seed/ /app/
WORKDIR /app
RUN git init -q -b main /app \
    && git -C /app config --local user.name "Bench Seed" \
    && git -C /app config --local user.email "seed@example.invalid" \
    && git -C /app config --local refract.plans.tracking untracked \
    && git -C /app add -A \
    && git -C /app commit -q -m "Initial commit" \
    && chmod -R a+rwX /app
