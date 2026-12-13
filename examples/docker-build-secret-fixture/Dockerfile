# Fixture for `paws docker --build-secret probe=env:PAWS_BUILD_SECRET_PROBE`. The
# build fails unless the secret is mounted with the expected value. Only its sha256
# is written here, so the value itself must appear nowhere in the build log, and
# it is never written into a layer.
#
# BuildKit leaves secret contents out of the cache key, so a cached RUN would pass
# whatever the secret held. PROBE_RUN is declared before the RUN to key it to the
# run: pass a fresh --build-arg PROBE_RUN=... for a real check.
FROM alpine:3.20
ARG PROBE_RUN=local
RUN --mount=type=secret,id=probe \
    sh -c 'test "$(sha256sum < /run/secrets/probe | cut -c1-64)" = 344ab25f7d32ffc8532ba0f1c59ffd2560db6861df9962b685c0c011ee91540e && echo build-secret-probe=mounted'
CMD ["echo", "docker-build-secret-fixture"]
