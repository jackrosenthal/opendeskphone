// SPDX-License-Identifier: GPL-2.0-or-later
/*
 * odp_vvx_ramboot: starts the loader patched into .odp_image from RAM, in
 * the CPU state BootL1 leaves, on the stock VVX kernel (Linux 2.6.27.18).
 * Built without kernel headers; module.S holds the module's layout.
 */

typedef unsigned char u8;
typedef unsigned int u32;
typedef unsigned long size_t;

#define EINVAL 22
#define ENOMEM 12
#define EIO 5

/* asm/mach/map.h */
#define MT_DEVICE 0

#define BOOT_IMAGE 0x00004000UL
#define BOOT_IMAGE_MAX 0x1f000UL
#define BOOT_MAGIC 0x0080babeU
#define LINK 0x4040U
#define STUB 0x001f0000UL

extern int printk(const char *fmt, ...);
extern void *__arm_ioremap(unsigned long phys, size_t size, unsigned int mtype);

/* module.S */
extern const u8 odp_image[];
extern const u8 ramboot_stub[], ramboot_stub_end[];
extern void ramboot_enter(volatile u32 *section) __attribute__((noreturn));

struct regs {
	volatile u8 *wdt, *dma0, *dma1, *esw, *clcd, *chipc;
};

static u32 word(const u8 *p)
{
	return p[0] | p[1] << 8 | p[2] << 16 | (u32)p[3] << 24;
}

/* bootblock::check_boot_image's rules. */
static int check(const u8 *image, u32 len)
{
	u32 sum = 0, i;

	if (len < 0x44 || len > BOOT_IMAGE_MAX || word(image + 4) != len ||
	    word(image + 8) != BOOT_MAGIC || word(image) != LINK)
		return 0;
	for (i = 0x0c; i < 0x40; i++)
		if (image[i])
			return 0;
	for (i = 0; i < len - 4; i++)
		sum += image[i];
	return sum == word(image + len - 4);
}

static void w32(volatile u8 *base, u32 off, u32 v)
{
	*(volatile u32 *)(base + off) = v;
}

static u32 r32(volatile u8 *base, u32 off)
{
	return *(volatile u32 *)(base + off);
}

static void stop_devices(const struct regs *r)
{
	/*
	 * SP805, decoded in 2 KiB, so the lock register is at +0x400: the
	 * stop of smol/chips/bcmring/src/watchdog.rs.
	 */
	w32(r->wdt, 0x400, 0x1acce551);
	w32(r->wdt, 0x008, 0);
	w32(r->wdt, 0x400, 0);

	/*
	 * DesignWare AHB DMAC (csp/dmacHw_reg.h): every channel off through
	 * ChEnReg's write enables, then DmaCfgReg off.  dma1 carries the
	 * Ethernet bridge's FIFOs (ODP's bcmring_enet.c).
	 */
	w32(r->dma0, 0x3a0, 0xff00);
	w32(r->dma0, 0x398, 0);
	w32(r->dma1, 0x3a0, 0xff00);
	w32(r->dma1, 0x398, 0);

	/*
	 * Switch IMP control, page 0 register 0x08 (csp/ethHw_reg.h; the slot
	 * is page << 11 | reg << 3, as in ODP's b53_bcmring.c): MAC Rx and Tx
	 * disabled, no frames to the CPU.
	 */
	w32(r->esw, 0x0 << 11 | 0x08 << 3, 0x03);

	/* PL111 (csp/clcdHw_reg.h): LCDControl off, interrupts masked. */
	w32(r->clcd, 0x18, r32(r->clcd, 0x18) & ~(1U << 11 | 1U << 0));
	w32(r->clcd, 0x1c, 0);

	/*
	 * SoftReset1: VPM_GLOBAL_HOLD and VPM_HOLD (csp/chipcHw_reg.h), the
	 * hold vpmHw_InitandHalt uses.
	 */
	w32(r->chipc, 0x80, r32(r->chipc, 0x80) | 1U << 31 | 1U << 30);
}

static int copy(volatile u8 *to, const u8 *from, u32 len)
{
	u32 i;

	for (i = 0; i < len; i += 4)
		*(volatile u32 *)(to + i) = word(from + i);
	for (i = 0; i < len; i += 4)
		if (*(volatile u32 *)(to + i) != word(from + i))
			return 0;
	return 1;
}

static void *map(unsigned long phys, size_t size)
{
	return __arm_ioremap(phys, size, MT_DEVICE);
}

static u32 irq_save(void)
{
	u32 cpsr;

	__asm__ volatile("mrs %0, cpsr\n\tcpsid if" : "=r"(cpsr) : : "memory");
	return cpsr;
}

static void irq_restore(u32 cpsr)
{
	__asm__ volatile("msr cpsr_c, %0" : : "r"(cpsr) : "memory");
}

__attribute__((section(".init.text"))) int init_module(void)
{
	const u8 *image = odp_image + 8;
	u32 len = word(odp_image + 4);
	u32 stub_len = ramboot_stub_end - ramboot_stub;
	u32 ttbr, cpsr;
	volatile u8 *boot, *stub, *ttb;
	struct regs r;

	if (word(odp_image) != 0x4950444f || !check(image, len)) {
		printk("<3>odp_vvx_ramboot: no boot image\n");
		return -EINVAL;
	}

	/* The translation table of the current process; TTBCR.N is 0. */
	__asm__ volatile("mrc p15, 0, %0, c2, c0, 0" : "=r"(ttbr));

	/* __arm_ioremap may sleep, so every mapping comes before the mask. */
	boot = map(BOOT_IMAGE, len);
	stub = map(STUB, 0x1000);
	ttb = map(ttbr & 0xffffc000, 0x1000);
	r.wdt = map(0x80017800, 0x1000);
	r.dma0 = map(0x30200000, 0x1000);
	r.dma1 = map(0x30300000, 0x1000);
	r.esw = map(0x30400000, 0x1000);
	r.clcd = map(0x30500000, 0x1000);
	r.chipc = map(0x80000000, 0x1000);
	if (!boot || !stub || !ttb || !r.wdt || !r.dma0 || !r.dma1 || !r.esw ||
	    !r.clcd || !r.chipc) {
		printk("<3>odp_vvx_ramboot: ioremap failed\n");
		return -ENOMEM;
	}

	cpsr = irq_save();
	stop_devices(&r);
	if (!copy(boot, image, len) || !copy(stub, ramboot_stub, stub_len)) {
		irq_restore(cpsr);
		printk("<3>odp_vvx_ramboot: RAM did not read back\n");
		return -EIO;
	}
	/* Entry 1 of the table maps 0x00100000–0x001fffff. */
	ramboot_enter((volatile u32 *)(ttb + 4));
}

__attribute__((section(".exit.text"))) void cleanup_module(void)
{
}
