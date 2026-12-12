# zold-kernel-modules — loadable modules (scaffold)

Status: **scaffold.**  Reserved for loadable kernel modules.  The
kernel currently links every driver in (UHCI/HID USB, framebuffer, UFS2,
...); there is no module format or loader.  This fails loudly until one
exists — shipping .ko-style blobs would be fake.
