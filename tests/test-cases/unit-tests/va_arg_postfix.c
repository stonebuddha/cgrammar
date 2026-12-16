#include <stdarg.h>

struct P { int a; int b[2]; };
typedef int (*fn_t)(int);

int postfix_after_va_arg(int n, ...)
{
    va_list ap;
    va_start(ap, n);
    int x = va_arg(ap, struct P).a;
    int y = va_arg(ap, struct P).b[1];
    int z = va_arg(ap, int *)[0];
    int w = va_arg(ap, struct P *)->a;
    int v = va_arg(ap, fn_t)(x);
    int u = -va_arg(ap, int);
    int t = (int)va_arg(ap, long) + sizeof va_arg(ap, int);
    va_end(ap);
    return x + y + z + w + v + u + t;
}
