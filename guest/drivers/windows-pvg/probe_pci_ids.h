// SPDX-License-Identifier: MIT

#ifndef PROBE_PCI_IDS_H
#define PROBE_PCI_IDS_H

// Kosmodrom's PCI function, the one ruxnwddm binds to.
static inline int ruxn_probe_pci_match(unsigned int vendor, unsigned int device)
{
	return vendor == 0x1af4 && device == 0x10f1;
}

#endif
