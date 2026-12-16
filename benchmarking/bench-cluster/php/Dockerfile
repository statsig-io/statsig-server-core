FROM composer:2.8.12@sha256:5248900ab8b5f7f880c2d62180e40960cd87f60149ec9a1abfd62ac72a02577c AS composer

# Security-supported PHP runtime. PHP 7.4 compatibility is covered by the
# verification containers in cli/src/docker/verification-containers.
FROM php:8.4.28-cli-bookworm@sha256:93a0fed307238c5645ccff9d4b87625bd5b96fdfa987e243dab531fd6140bac8

RUN apt-get update \
    && apt-get install -y --no-install-recommends unzip libzip-dev libffi-dev \
    && rm -rf /var/lib/apt/lists/*
RUN docker-php-ext-install zip ffi
COPY --from=composer /usr/bin/composer /usr/local/bin/composer

WORKDIR /app

RUN echo "ffi.enable=1" >> /usr/local/etc/php/conf.d/docker-php-ext-ffi.ini

COPY . .
RUN composer install
RUN php --version
RUN php -r 'FFI::cdef("int abs(int);"); echo "PHP benchmark image preflight: FFI ready\n";'

CMD ["php", "main.php"]
