#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>

#pragma GCC visibility push(hidden)

long __isoc23_strtol(const char *text, char **end, int base) {
  return strtol(text, end, base);
}

int __isoc23_sscanf(const char *text, const char *format, ...) {
  va_list places;
  va_start(places, format);
  int found = vsscanf(text, format, places);
  va_end(places);

  return found;
}
