// The radio's own LZ4 codec (core/cps/cps_lz4.c, staged from the firmware tree at the pinned commit by lz4-oracle.sh)
// as an oracle for crates/dm32-proto/src/lz4.rs. One hex line in, one line out, until end of input:
//
//   lz4-oracle enc   block (any length up to 65535)  ->  cps_lz4_encode's stream (hex)
//   lz4-oracle dec   stream                          ->  W:f:d 1:f:d 7:f:d 61:f:d OUT
//
// For dec, the stream goes to cps_lz4_dec_feed for a 4096-byte block whole (W) and in pieces of 1, 7 and 61 bytes
// (61: a DATA's most). f is the index of the first piece whose feed returned false (-1: none), d is
// cps_lz4_dec_done afterwards (0/1). OUT is the decoded block (hex) when the whole feed was done, else "-".
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "cps/cps_lz4.h"

#define BLOCK 4096u

static int hexval(int c)
{
	if (c >= '0' && c <= '9') return c - '0';
	if (c >= 'a' && c <= 'f') return c - 'a' + 10;
	if (c >= 'A' && c <= 'F') return c - 'A' + 10;
	return -1;
}

// One line of hex into buf; returns its byte count, -1 at end of input, -2 on bad hex
static long read_hex(unsigned char *buf, size_t cap)
{
	size_t n = 0;
	int c, hi = -1, any = 0;
	while ((c = getchar()) != EOF && c != '\n') {
		any = 1;
		if (c == '\r') continue;
		int v = hexval(c);
		if (v < 0 || n >= cap) return -2;
		if (hi < 0) {
			hi = v;
		} else {
			buf[n++] = (unsigned char)(hi << 4 | v);
			hi = -1;
		}
	}
	if (c == EOF && !any) return -1;
	return hi < 0 ? (long)n : -2;
}

static void put_hex(const unsigned char *b, size_t n)
{
	for (size_t i = 0; i < n; i++) printf("%02x", b[i]);
}

static void dec(const unsigned char *s, size_t n)
{
	static const size_t pieces[] = { 0, 1, 7, 61 };
	static unsigned char out[BLOCK];
	int whole_done = 0;
	for (unsigned p = 0; p < 4; p++) {
		size_t piece = pieces[p] ? pieces[p] : (n ? n : 1);
		cps_lz4_dec_t d;
		long fail = -1, idx = 0;
		memset(out, 0xEE, sizeof(out));
		cps_lz4_dec_init(&d, out, BLOCK);
		for (size_t off = 0; off < n; off += piece, idx++) {
			size_t k = n - off < piece ? n - off : piece;
			if (!cps_lz4_dec_feed(&d, s + off, (uint32_t)k) && fail < 0) fail = idx;
		}
		int done = cps_lz4_dec_done(&d);
		if (p == 0) {
			printf("W:%ld:%d", fail, done);
			whole_done = done;
		} else {
			printf(" %zu:%ld:%d", piece, fail, done);
		}
	}
	printf(" ");
	if (whole_done) {	// the buffer was reused by the pieces: decode the whole feed again for OUT
		cps_lz4_dec_t d;
		cps_lz4_dec_init(&d, out, BLOCK);
		cps_lz4_dec_feed(&d, s, (uint32_t)n);
		put_hex(out, BLOCK);
	} else {
		printf("-");
	}
	printf("\n");
}

int main(int argc, char **argv)
{
	static unsigned char in[1u << 17], out[1u << 18];
	if (argc != 2 || (strcmp(argv[1], "enc") != 0 && strcmp(argv[1], "dec") != 0)) {
		fprintf(stderr, "usage: lz4-oracle enc|dec < hex lines\n");
		return 2;
	}
	int enc = strcmp(argv[1], "enc") == 0;
	long n;
	while ((n = read_hex(in, sizeof(in))) != -1) {
		if (n < 0) {
			fprintf(stderr, "bad hex line\n");
			return 2;
		}
		if (enc) {
			if (n > 65535) {
				fprintf(stderr, "block longer than 65535\n");
				return 2;
			}
			uint32_t m = cps_lz4_encode(in, (uint32_t)n, out, 0, sizeof(out));
			put_hex(out, m);
			printf("\n");
		} else {
			dec(in, (size_t)n);
		}
	}
	return 0;
}
