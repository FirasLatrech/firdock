# What runs on Firdock

Tried on 27 December 2026 on an M2 Pro with macOS 26, Docker Engine 29.5.2 and Firdock's own kernel 6.18.71.

"Works" means more than starting. Databases and other services were written to, restarted, and read again. Tools did their job through Docker's socket. Where something failed, the same was tried with `--runtime runc` or in the official `docker:dind` image, which has nothing of Firdock's but the kernel, to find out whose fault it is.

